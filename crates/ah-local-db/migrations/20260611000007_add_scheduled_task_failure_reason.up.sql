-- Scheduled Tasks S.8: structured failure_reason on run rows + per-task
-- timeout and notify_on_failure controls.
--
-- The pre-S.8 schema stores failure causes in the free-text `error`
-- column.  S.8 adds a structured `failure_reason` column so callers can
-- categorise terminal failures without parsing the free text:
--
--   * "NoMatchingExecutor" -- the executor matcher refused the fire
--     because no enrolled executor advertises the required features
--     (Executor-Enrollment §6.8 + the spec verification point 25).
--   * "Timeout"            -- the new Runner timeout watcher cancelled a
--     run whose `started_at + task.timeout_secs < now` (verification
--     point 26).
--
-- The free-text `error` column remains for arbitrary error messages
-- (transport errors, dispatcher rejections, etc.); the two columns are
-- complementary.
--
-- The new `timeout_secs` column on `scheduled_tasks` carries the
-- per-task timeout the Runner uses to flip runaway runs to
-- Failed(failure_reason="Timeout"); `None` (NULL) disables the
-- timeout watcher for that row.
--
-- The new `notify_on_failure` column is a forward-compat hook for the
-- Notification Routing integration described in S.8 deliverables; the
-- Runner emits a `ScheduledTaskFailed` notification when this is `1`
-- and the run reaches a terminal Failed state.
--
-- See specs/Public/Scheduled-Tasks.md §"Configuration model" + §"Run
-- history" for the canonical definitions.

ALTER TABLE scheduled_task_runs
    ADD COLUMN failure_reason TEXT;

ALTER TABLE scheduled_tasks
    ADD COLUMN timeout_secs INTEGER;

ALTER TABLE scheduled_tasks
    ADD COLUMN notify_on_failure INTEGER NOT NULL DEFAULT 0;
