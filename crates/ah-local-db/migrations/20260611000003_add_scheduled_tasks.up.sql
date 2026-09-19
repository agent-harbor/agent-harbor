-- Scheduled Tasks S.1: persistence schema.
--
-- See specs/Public/Scheduled-Tasks.md §"Database schema".
--
-- A Scheduled Task is a regular Agent Harbor task whose trigger is a
-- time-based schedule (cron, interval, or RRULE subset) rather than a
-- direct operator invocation.  This migration lands the two tables
-- backing the entire subsystem:
--
--   * `scheduled_tasks` -- canonical configuration (tenant-scoped,
--     soft-delete via `status = 'Disabled'`).
--   * `scheduled_task_runs` -- per-fire history; the UNIQUE index on
--     `(scheduled_task_id, fire_at)` deduplicates multi-host fire
--     claims so a second host racing for the same fire observes the
--     UNIQUE constraint violation and skips.
--
-- Column encodings (kept in sync with
-- `crates/ah-local-db/src/scheduled_tasks.rs` + the Rust types in
-- `crates/ah-domain-types/src/scheduled_task.rs`):
--
--   * Complex fields (enum payload variants, structs) are stored as
--     JSON text in `_json` columns.  Phase F established (and AMPA
--     E.4 confirmed) that postcard cannot round-trip serde
--     adjacently-tagged enums without an envelope, while JSON tolerates
--     every shape and remains inspectable via `sqlite3`.
--
--   * Enum tag columns (`status`, `concurrency_policy`,
--     `state`, `last_run_state`) hold the serde JSON form of the Rust
--     enum variant ("Enabled", "Forbid", "Pending", ...) so the wire
--     shape lines up with the REST surface.
--
--   * Timestamps hold RFC 3339 UTC strings -- same convention as
--     every other timestamp column in the workspace.
--
-- Soft-delete: `DELETE /api/v1/scheduled-tasks/{id}` flips
-- `status` to `Disabled` rather than removing the row so the
-- run-history rows still resolve through their FOREIGN KEY.  The
-- default list handler filters Disabled rows out.

CREATE TABLE scheduled_tasks (
    id                          TEXT PRIMARY KEY,         -- UUIDv7
    tenant_id                   TEXT NOT NULL,
    name                        TEXT NOT NULL,
    description                 TEXT,
    status                      TEXT NOT NULL,            -- 'Enabled' | 'Paused' | 'Disabled'
    paused_until                TEXT,                     -- RFC3339 or NULL
    schedule_spec_json          TEXT NOT NULL,            -- ScheduleSpec JSON
    target_spec_json            TEXT NOT NULL,            -- ScheduledTaskSpec JSON
    concurrency_policy          TEXT NOT NULL,            -- 'Allow' | 'Forbid' | 'Replace'
    misfire_policy_json         TEXT NOT NULL,            -- MisfirePolicy JSON
    history_retention_json      TEXT NOT NULL,            -- HistoryRetention JSON
    next_fire_at                TEXT,                     -- scheduler bookkeeping
    last_fire_at                TEXT,
    last_run_state              TEXT,                     -- RunState JSON tag or NULL
    consecutive_failure_count   INTEGER NOT NULL DEFAULT 0,
    created_at                  TEXT NOT NULL,
    updated_at                  TEXT NOT NULL,
    UNIQUE (tenant_id, name)
);
CREATE INDEX ix_scheduled_tasks_due
    ON scheduled_tasks (status, next_fire_at)
    WHERE status = 'Enabled';
CREATE INDEX ix_scheduled_tasks_tenant ON scheduled_tasks (tenant_id);

CREATE TABLE scheduled_task_runs (
    id                  TEXT PRIMARY KEY,
    scheduled_task_id   TEXT NOT NULL,
    tenant_id           TEXT NOT NULL,
    fire_at             TEXT NOT NULL,
    started_at          TEXT,
    ended_at            TEXT,
    state               TEXT NOT NULL,            -- RunState JSON tag
    target_session_id   TEXT,                     -- if Spawned a session
    target_task_id      TEXT,                     -- if produced a workspace task
    error               TEXT,
    metadata_json       TEXT,
    created_at          TEXT NOT NULL,
    UNIQUE (scheduled_task_id, fire_at),
    FOREIGN KEY (scheduled_task_id) REFERENCES scheduled_tasks (id) ON DELETE CASCADE
);
CREATE INDEX ix_scheduled_task_runs_task
    ON scheduled_task_runs (scheduled_task_id, fire_at DESC);
CREATE INDEX ix_scheduled_task_runs_state
    ON scheduled_task_runs (state) WHERE state IN ('Pending', 'Running');
