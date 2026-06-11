-- Reverse of S.1 Scheduled Tasks schema migration.
DROP INDEX IF EXISTS ix_scheduled_task_runs_state;
DROP INDEX IF EXISTS ix_scheduled_task_runs_task;
DROP TABLE IF EXISTS scheduled_task_runs;

DROP INDEX IF EXISTS ix_scheduled_tasks_tenant;
DROP INDEX IF EXISTS ix_scheduled_tasks_due;
DROP TABLE IF EXISTS scheduled_tasks;
