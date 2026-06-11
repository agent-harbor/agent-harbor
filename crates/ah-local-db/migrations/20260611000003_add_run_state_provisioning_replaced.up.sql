-- Scheduled Tasks S.5: extend the run-state machine + add structured
-- skipped_reason column.
--
-- The `state` column on `scheduled_task_runs` is plain TEXT so the new
-- `Provisioning` and `Replaced` variants land without a schema change
-- (the Rust enum's serde tags are the only authoritative encoding).
-- We add the `skipped_reason` column here so the runtime can record
-- structured causes (`ConcurrencyForbid`, `Misfire`, `ConcurrencyReplace`)
-- alongside the existing free-text `error` column without overloading
-- it.
--
-- See specs/Public/Scheduled-Tasks.md §"Concurrency policy" and the
-- S.5 milestone for context.

ALTER TABLE scheduled_task_runs
    ADD COLUMN skipped_reason TEXT;

-- Rebuild the in-flight index so it also covers the new
-- `Provisioning` state.  The `has_in_flight_run` / `list_in_flight_run_ids`
-- helpers + the reaper's "never prune in-flight" guard all rely on this
-- index to keep concurrency-policy enforcement O(log n) under load.
DROP INDEX IF EXISTS ix_scheduled_task_runs_state;
CREATE INDEX ix_scheduled_task_runs_state
    ON scheduled_task_runs (state)
    WHERE state IN ('Pending', 'Provisioning', 'Running');
