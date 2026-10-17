-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261016900001_gw2_operations. Buffered and consumed wait events
-- are lost (waits that already consumed one keep its payload as their
-- result); running executions lose their leases, so an operation cannot tell
-- an interrupted run from a live one until its session reports; event waits
-- lose their registration order; answered feedback requests keep their answer
-- but not when it was given.

DROP INDEX IF EXISTS idx_task_wait_events_received;

DROP INDEX IF EXISTS idx_task_wait_events_consumer;

DROP INDEX IF EXISTS idx_task_wait_events_pending;

DROP TABLE IF EXISTS task_wait_events;

ALTER TABLE feedback_requests DROP COLUMN answered_at;

DROP INDEX IF EXISTS idx_task_operations_unsettled;

DROP INDEX IF EXISTS idx_task_operations_wait_registration;

ALTER TABLE task_operations DROP COLUMN wait_received_before;

ALTER TABLE task_operations DROP COLUMN wait_registered_at;

ALTER TABLE task_operations DROP COLUMN wait_correlation;

ALTER TABLE task_operations DROP COLUMN wait_event_name;

ALTER TABLE task_operations DROP COLUMN execution_started_at;

ALTER TABLE task_operations DROP COLUMN execution_deadline;

ALTER TABLE task_operations DROP COLUMN execution_owner;

ALTER TABLE task_operations DROP COLUMN execution_session_id;
