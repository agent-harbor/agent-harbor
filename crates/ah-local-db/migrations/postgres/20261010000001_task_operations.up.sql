-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- `task_operations`: the durable operations of a task
-- (specs/Graph-Workflows.md, "Shared operation API"; milestone GW1).
-- The PostgreSQL half of the SQLite migration of the same version.
--
-- An operation is work a program or a graph asks the server to run exactly
-- once per stable key. Its intent, dispatch claim, attempts, receipts, result
-- and event log are server state: they live here, beside the task and its
-- sessions, and never in the task workspace, which the task's own agents can
-- write (State-Persistence.md: the database is the one source of truth every
-- replica of an active-active fleet reads and writes).
--
-- * Creation is a uniqueness-enforced insert. The primary key carries the
--   server-derived operation id, a digest of (task, scope, key); the unique
--   key states the same identity in its parts, so of two replicas recording
--   one key exactly one row exists.
-- * Every later write is a compare-and-swap on `revision`.
-- * `claim_attempt`/`claim_owner`/`claim_deadline` are the dispatch claim; a
--   claim whose deadline has passed may be taken over
--   (Durable-Execution-State-and-HA.md).
-- * `bound_session_id` is the session bound as the operation's execution,
--   under a partial unique index led by `org_id`: the database refuses to
--   bind one session to two operations, so of two replicas adopting one
--   session under different keys exactly one insert succeeds.
-- * `document` is the operation's record and event log as JSON.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): every row belongs to one
-- organization, so `ah-migrate` converges the relation to the forced tenant
-- floor on `org_id` and grants the request role SELECT, INSERT and UPDATE
-- only. Nothing hosted deletes an operation; rows go with their task through
-- the cascade, which runs as the referenced table's owner. The product
-- background login reads settled operations only, through one named SELECT
-- policy, for the orphan sweep (`idx_task_operations_operation` serves its
-- lookup by operation id).
--
-- The task reference is (task, organization): an operation can only belong to
-- a task of its own organization, which the database enforces rather than
-- every writer (a signed request for one organization cannot attach a row to
-- another organization's task, even though the foreign-key check itself is not
-- subject to row security). `tasks.id` is already the primary key, so the
-- unique constraint on `(id, org_id)` constrains nothing new; it exists to be
-- referenced. `org_id` has the type of `tasks.org_id` for the same reason.

ALTER TABLE tasks ADD CONSTRAINT tasks_id_org_id_key UNIQUE (id, org_id);

CREATE TABLE task_operations (
    org_id              uuid NOT NULL,
    task_id             text NOT NULL,
    operation_id        text NOT NULL,
    run_id              text DEFAULT ''::text NOT NULL,
    definition_revision text DEFAULT ''::text NOT NULL,
    operation_key       text NOT NULL,
    status              text NOT NULL,
    revision            bigint NOT NULL,
    claim_attempt       bigint,
    claim_owner         text,
    claim_deadline      text,
    bound_session_id    text,
    document            text NOT NULL,
    created_at          text NOT NULL,
    updated_at          text NOT NULL,
    CONSTRAINT task_operations_pkey PRIMARY KEY (org_id, task_id, operation_id),
    CONSTRAINT task_operations_scope_key_key
        UNIQUE (org_id, task_id, run_id, definition_revision, operation_key),
    CONSTRAINT task_operations_task_id_org_id_fkey
        FOREIGN KEY (task_id, org_id) REFERENCES tasks(id, org_id) ON DELETE CASCADE
);

CREATE INDEX idx_task_operations_task_status
    ON task_operations USING btree (org_id, task_id, status);

CREATE UNIQUE INDEX idx_task_operations_bound_session
    ON task_operations USING btree (org_id, bound_session_id)
    WHERE bound_session_id IS NOT NULL;

CREATE INDEX idx_task_operations_operation
    ON task_operations USING btree (org_id, operation_id);
