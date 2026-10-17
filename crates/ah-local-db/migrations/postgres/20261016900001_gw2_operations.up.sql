-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Script, workflow, integration and wait operations
-- (specs/Graph-Workflows.md, "Shared operation API"; milestone GW2).
-- The PostgreSQL half of the SQLite migration of the same version, which
-- explains each column; in short:
--
-- 1. `task_operations.execution_*`: the lease an executor renews on a running
--    `script`/`workflow` operation, outside the compare-and-swap document.
-- 2. `task_operations.wait_*`: the immutable registration of an event `wait`
--    (what it matches, when it registered, its timeout horizon), which lets
--    the consuming statement serve every event to the earliest-registered
--    wait that can take it.
-- 3. `feedback_requests.answered_at`: when a request was answered.
-- 4. `task_wait_events`: events buffered for `wait` operations. Delivery is a
--    uniqueness-enforced insert on (task, event id); the per-task buffer quota
--    is a predicate of the same insert, and the inserts of one task serialize
--    on a transaction-scoped advisory lock so concurrent deliveries under
--    READ COMMITTED cannot overshoot it. Consuming is a conditional update
--    claiming an unconsumed row for one wait operation; the partial unique
--    index on (task, consumer) makes the database refuse a second event for
--    one wait.
--
-- Hosted posture (Hosted-Tenant-Isolation.md). Request traffic reaches both
-- relations in the owning organization's signed tenant transaction — and so
-- does the operation progress driver, the periodic pass every replica runs so
-- waits, recoveries and timeouts advance without a client reading the
-- operation: it only LISTS unsettled operations across organizations on the
-- product background login (`ah_session_delivery_worker`, one SELECT-only
-- policy on `task_operations` and a column-level SELECT of only the scan's
-- columns, both converged by `ah-migrate`), and reads each whole operation
-- and makes every write on the request login, signed for that operation's
-- organization. No
-- worker holds any authority on `task_wait_events`.
--
-- `org_id` has the type of `tasks.org_id`, which the composite foreign key
-- requires.

ALTER TABLE task_operations ADD COLUMN execution_session_id text;

ALTER TABLE task_operations ADD COLUMN execution_owner text;

ALTER TABLE task_operations ADD COLUMN execution_deadline text;

ALTER TABLE task_operations ADD COLUMN execution_started_at text;

ALTER TABLE task_operations ADD COLUMN wait_event_name text;

ALTER TABLE task_operations ADD COLUMN wait_correlation text;

ALTER TABLE task_operations ADD COLUMN wait_registered_at text;

ALTER TABLE task_operations ADD COLUMN wait_received_before text;

CREATE INDEX idx_task_operations_wait_registration
    ON task_operations USING btree
       (org_id, task_id, wait_event_name, wait_registered_at, operation_id)
    WHERE wait_event_name IS NOT NULL;

CREATE INDEX idx_task_operations_unsettled
    ON task_operations USING btree
       (((org_id)::text), task_id, created_at, operation_id)
    WHERE status IN ('pending', 'running');

ALTER TABLE feedback_requests ADD COLUMN answered_at timestamp with time zone;

CREATE TABLE task_wait_events (
    org_id                uuid NOT NULL,
    task_id               text NOT NULL,
    event_id              text NOT NULL,
    event_name            text NOT NULL,
    correlation           text DEFAULT ''::text NOT NULL,
    payload               text NOT NULL,
    received_at           text NOT NULL,
    consumed_by_operation text,
    consumed_at           text,
    CONSTRAINT task_wait_events_pkey PRIMARY KEY (org_id, task_id, event_id),
    CONSTRAINT task_wait_events_task_id_org_id_fkey
        FOREIGN KEY (task_id, org_id) REFERENCES tasks(id, org_id) ON DELETE CASCADE
);

CREATE INDEX idx_task_wait_events_pending
    ON task_wait_events USING btree (org_id, task_id, event_name, correlation, received_at)
    WHERE consumed_by_operation IS NULL;

CREATE UNIQUE INDEX idx_task_wait_events_consumer
    ON task_wait_events USING btree (org_id, task_id, consumed_by_operation)
    WHERE consumed_by_operation IS NOT NULL;

CREATE INDEX idx_task_wait_events_received
    ON task_wait_events USING btree (org_id, task_id, received_at);
