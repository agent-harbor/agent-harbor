-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Script, workflow, integration and wait operations
-- (specs/Graph-Workflows.md, "Shared operation API"; milestone GW2).
--
-- 1. The execution lease of a `script` or `workflow` operation.
--
--    Such an operation runs as an execution session on an executor. While the
--    run is in progress the executor renews a lease on the operation's row; an
--    operation whose bound execution stopped renewing it before reporting an
--    outcome was interrupted (its executor crashed or was cut off), which
--    every replica can see from the database alone.
--
--    * `execution_session_id` names the session the lease is for. A lease for
--      any other session than the bound one is no lease at all: a retry binds
--      a new session, and the old run's lease must not speak for it.
--    * `execution_owner` is the executor instance renewing it (diagnostic).
--    * `execution_deadline` is the RFC 3339 instant after which the run is
--      presumed interrupted.
--    * `execution_started_at` is set once the run's process has been started.
--      A run interrupted before that started nothing, so retrying it repeats
--      no effect; one interrupted after it may have performed effects.
--
--    The lease lives in its own columns, outside the compare-and-swap
--    document, so renewing it neither advances the operation's revision (and
--    ETag) nor can be overwritten by a writer that read the row before the
--    renewal.
--
-- 2. The registration of an event `wait`.
--
--    An event wait is registered when it is recorded, and the columns below
--    are written by that insert and never changed. They let the database
--    serve every event to the EARLIEST-registered wait that can take it: a
--    wait consumes an event only when no wait registered before it, still
--    unsettled and not yet holding an event, matches the same event
--    (`TaskWaitEventStore::consume`). Delivery order is therefore
--    registration order whichever replica evaluates which wait first.
--
--    * `wait_event_name` / `wait_correlation` are what the wait matches
--      (`NULL` correlation: any correlation key of that event name);
--    * `wait_registered_at` orders registrations (fixed-width UTC text, so
--      lexical order is instant order; ties fall back to `operation_id`);
--    * `wait_received_before` is the wait's timeout horizon: it never takes an
--      event received after it gave up, so it does not hold such an event
--      back from a later wait either.
--
-- 3. `feedback_requests.answered_at`: when a request was answered. A
--    human-response wait settles only from an answer given before its
--    timeout, which `updated_at` (rewritten by delivery bookkeeping after the
--    answer) cannot tell.
--
-- 4. `task_wait_events`: events delivered to a task for its `wait` operations
--    (specs/Trigger-Bindings.md, "Dispatch semantics").
--
--    An event is buffered here when it is delivered, whether or not a wait
--    for it exists yet, so an event that arrives before its wait, or while
--    every replica that could evaluate the wait is down, is still found by
--    the wait. These are server state, beside the task and its operations,
--    never files in the task workspace its agents can write.
--
--    * Delivery is a uniqueness-enforced insert on (task, event id): a
--      producer that redelivers the same event id is recognised, not
--      buffered twice.
--    * Consuming is a conditional update that claims an unconsumed row for
--      one wait operation (`consumed_by_operation`). Of two waits racing for
--      one event, on any replicas, exactly one claims it — the earlier
--      registered, by (2); the partial unique index on (task, consumer) makes
--      the database refuse a second event for one wait.
--    * `correlation` is '' when the event carries none, so the pending-event
--      index compares it as a value.
--
--    The task reference is (task, organization), as for `task_operations`: an
--    event can only belong to a task of its own organization.

ALTER TABLE task_operations ADD COLUMN execution_session_id TEXT;

ALTER TABLE task_operations ADD COLUMN execution_owner TEXT;

ALTER TABLE task_operations ADD COLUMN execution_deadline TEXT;

ALTER TABLE task_operations ADD COLUMN execution_started_at TEXT;

ALTER TABLE task_operations ADD COLUMN wait_event_name TEXT;

ALTER TABLE task_operations ADD COLUMN wait_correlation TEXT;

ALTER TABLE task_operations ADD COLUMN wait_registered_at TEXT;

ALTER TABLE task_operations ADD COLUMN wait_received_before TEXT;

-- The waits an event could go to, in registration order.
CREATE INDEX idx_task_operations_wait_registration
    ON task_operations(org_id, task_id, wait_event_name, wait_registered_at, operation_id)
    WHERE wait_event_name IS NOT NULL;

-- The progress driver's scan of unsettled operations across organizations
-- (`TaskOperationSweepReader::unsettled_after`): keyed and ordered by exactly
-- the scan's keyset, with the organization as text (the PostgreSQL column is
-- a uuid, and both backends page in the same order), so each page is a range
-- read of this index.
CREATE INDEX idx_task_operations_unsettled
    ON task_operations(CAST(org_id AS TEXT), task_id, created_at, operation_id)
    WHERE status IN ('pending', 'running');

ALTER TABLE feedback_requests ADD COLUMN answered_at TEXT;

CREATE TABLE task_wait_events (
    org_id                TEXT NOT NULL,
    task_id               TEXT NOT NULL,
    event_id              TEXT NOT NULL,
    event_name            TEXT NOT NULL,
    correlation           TEXT NOT NULL DEFAULT '',
    payload               TEXT NOT NULL,
    received_at           TEXT NOT NULL,
    consumed_by_operation TEXT,
    consumed_at           TEXT,
    PRIMARY KEY (org_id, task_id, event_id),
    FOREIGN KEY (task_id, org_id) REFERENCES tasks(id, org_id) ON DELETE CASCADE
);

CREATE INDEX idx_task_wait_events_pending
    ON task_wait_events(org_id, task_id, event_name, correlation, received_at)
    WHERE consumed_by_operation IS NULL;

CREATE UNIQUE INDEX idx_task_wait_events_consumer
    ON task_wait_events(org_id, task_id, consumed_by_operation)
    WHERE consumed_by_operation IS NOT NULL;

CREATE INDEX idx_task_wait_events_received
    ON task_wait_events(org_id, task_id, received_at);
