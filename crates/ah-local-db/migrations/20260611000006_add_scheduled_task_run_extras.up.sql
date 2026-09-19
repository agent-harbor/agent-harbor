-- Scheduled Tasks S.6: per-run extras (override prompts + label
-- pass-through).
--
-- The S.6 trigger endpoint (`POST /api/v1/scheduled-tasks/{id}/trigger`)
-- accepts an optional `override_prompt` + `labels` payload that must
-- not pollute the canonical stored task spec.  Rather than widen
-- `scheduled_task_runs` with two additional columns that are NULL for
-- 99% of rows, we land a side table keyed `(run_id)` that holds the
-- one-off prompt + label set.  The matching run row stores a small
-- JSON pointer (`{"override_prompt_id": "..."}`) in `metadata_json` so
-- a reader can JOIN to recover the extras.
--
-- Lifecycle:
--   * Inserted by the trigger handler when at least one of
--     `override_prompt` / `labels` is supplied.
--   * Cleaned up via `ON DELETE CASCADE` from the parent run row when
--     the history-retention reaper (S.5) deletes the run.
--
-- See specs/Public/Scheduled-Tasks.md §"Lifecycle controls" + the S.6
-- milestone entry in Scheduled-Tasks.milestones.org for the design
-- rationale.

CREATE TABLE scheduled_task_run_extras (
    id              TEXT PRIMARY KEY,         -- UUIDv7
    run_id          TEXT NOT NULL,
    tenant_id       TEXT NOT NULL,
    override_prompt TEXT,
    labels_json     TEXT,                     -- JSON array of strings
    created_at      TEXT NOT NULL,
    UNIQUE (run_id),
    FOREIGN KEY (run_id) REFERENCES scheduled_task_runs (id) ON DELETE CASCADE
);
CREATE INDEX ix_run_extras_tenant ON scheduled_task_run_extras (tenant_id);
