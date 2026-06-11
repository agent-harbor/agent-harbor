-- Reverse of 20260611000007_add_scheduled_task_failure_reason.up.sql

ALTER TABLE scheduled_tasks
    DROP COLUMN notify_on_failure;

ALTER TABLE scheduled_tasks
    DROP COLUMN timeout_secs;

ALTER TABLE scheduled_task_runs
    DROP COLUMN failure_reason;
