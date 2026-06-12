-- Reverse of 20260612000001_add_scheduled_tasks_wakeup_signals.up.sql

DROP INDEX IF EXISTS ix_st_wakeup_unconsumed;
DROP TABLE IF EXISTS scheduled_tasks_wakeup_signals;
