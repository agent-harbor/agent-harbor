-- Reverse of S.5 run-state extension.  SQLite ALTER TABLE does not
-- support DROP COLUMN before 3.35; this project pins a newer sqlite so
-- DROP COLUMN is available.  The Postgres path uses the same syntax.

DROP INDEX IF EXISTS ix_scheduled_task_runs_state;
CREATE INDEX ix_scheduled_task_runs_state
    ON scheduled_task_runs (state)
    WHERE state IN ('Pending', 'Running');

ALTER TABLE scheduled_task_runs
    DROP COLUMN skipped_reason;
