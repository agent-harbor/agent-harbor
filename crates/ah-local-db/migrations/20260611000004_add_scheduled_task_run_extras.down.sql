-- Reverse the S.6 run-extras table.
DROP INDEX IF EXISTS ix_run_extras_tenant;
DROP TABLE IF EXISTS scheduled_task_run_extras;
