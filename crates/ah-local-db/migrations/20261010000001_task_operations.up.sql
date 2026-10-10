-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- `task_operations`: the durable operations of a task
-- (specs/Graph-Workflows.md, "Shared operation API"; milestone GW1).
--
-- An operation is work a program or a graph asks the server to run exactly
-- once per stable key. Its intent, dispatch claim, attempts, receipts, result
-- and event log are server state: they live here, beside the task and its
-- sessions, and never in the task workspace, which the task's own agents can
-- write (State-Persistence.md: the database is the one source of truth every
-- replica reads and writes).
--
-- * Creation is a uniqueness-enforced insert. The primary key carries the
--   server-derived operation id, a digest of (task, scope, key); the unique
--   key states the same identity in its parts, so of two replicas recording
--   one key exactly one row exists.
-- * Every later write is a compare-and-swap on `revision`: a writer names the
--   revision it read and loses if another replica wrote first.
-- * `claim_attempt`/`claim_owner`/`claim_deadline` are the dispatch claim: the
--   attempt a replica is about to start a session for, which replica, and
--   until when the claim is honoured. A claim whose deadline has passed may be
--   taken over; that is how a dispatch left in doubt by a crash is finished
--   (Durable-Execution-State-and-HA.md: no two replicas act on one effect
--   while the owner is live).
-- * `bound_session_id` is the session bound as the operation's execution.
--   It is a column, under a partial unique index, so the database itself
--   refuses to bind one session to two operations: of two requests adopting
--   one session under different keys, on any replicas, exactly one insert
--   succeeds. An operation with no execution yet binds nothing.
-- * `document` is the operation's record and event log as JSON, the shape the
--   REST contract serves.
--
-- `run_id` and `definition_revision` are '' when the scope names none, so the
-- unique key compares them as values rather than as NULLs.
--
-- `idx_task_operations_operation` serves the lookup of an operation by its id
-- alone: the orphan sweep goes from a session's server-owned `sdk.operation`
-- label to the operation it names.
--
-- The task reference is (task, organization): an operation can only belong to
-- a task of its own organization, which the database enforces rather than
-- every writer. `tasks.id` is already unique, so the unique index on
-- `(id, org_id)` constrains nothing new; it exists to be referenced.

CREATE UNIQUE INDEX idx_tasks_id_org ON tasks(id, org_id);

CREATE TABLE task_operations (
    org_id              TEXT NOT NULL,
    task_id             TEXT NOT NULL,
    operation_id        TEXT NOT NULL,
    run_id              TEXT NOT NULL DEFAULT '',
    definition_revision TEXT NOT NULL DEFAULT '',
    operation_key       TEXT NOT NULL,
    status              TEXT NOT NULL,
    revision            INTEGER NOT NULL,
    claim_attempt       INTEGER,
    claim_owner         TEXT,
    claim_deadline      TEXT,
    bound_session_id    TEXT,
    document            TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    PRIMARY KEY (org_id, task_id, operation_id),
    UNIQUE (org_id, task_id, run_id, definition_revision, operation_key),
    FOREIGN KEY (task_id, org_id) REFERENCES tasks(id, org_id) ON DELETE CASCADE
);

CREATE INDEX idx_task_operations_task_status
    ON task_operations(org_id, task_id, status);

CREATE UNIQUE INDEX idx_task_operations_bound_session
    ON task_operations(org_id, bound_session_id)
    WHERE bound_session_id IS NOT NULL;

CREATE INDEX idx_task_operations_operation
    ON task_operations(org_id, operation_id);
