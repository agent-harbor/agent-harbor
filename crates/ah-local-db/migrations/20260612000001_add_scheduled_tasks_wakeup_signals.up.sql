-- Cross-host wakeup queue for the Scheduled Tasks Runner.
--
-- The Phase S.4 Runner re-polls the store on a fixed `poll_interval`
-- (default 5 s).  When a REST PATCH / pause / resume / trigger lands
-- on the SAME host as the Runner, the in-process
-- `AppState::scheduled_tasks_wakeup_tx` mpsc channel signals the
-- Runner to re-poll immediately.  That signal does NOT cross hosts.
--
-- Phase S.4 follow-on (Wave B): we add a DB-backed signal queue so a
-- PATCH that lands on host A propagates to a Runner running on host B
-- within the configured `wakeup_burst_interval` instead of the natural
-- `poll_interval`.  The Runner drains unconsumed signals on every
-- poll iteration; when at least one signal has been observed in the
-- last `wakeup_burst_window` (default 1 s), the Runner shortens its
-- next sleep horizon to `wakeup_burst_interval` (default 50 ms) — the
-- "wake-then-relax" pattern that keeps cross-host PATCHes propagating
-- within a few hundred ms without busy-looping the DB.
--
-- Schema notes:
--   * `scheduled_task_id` is NULL for a "global" wakeup (e.g. a
--     resume-reaper sweep that touches every task in the tenant); the
--     Runner does not currently distinguish global from per-task
--     signals — it always re-polls the full due-now set — but the
--     column is forward-compat for a future targeted dispatch.
--   * `kind` is a free-form short tag (`patch`, `pause`, `resume`,
--     `trigger`) carried purely for the debugging trail; the Runner
--     does not branch on it today.
--   * `consumed_at` is set transactionally by the Runner's drain
--     helper; the partial index covers `consumed_at IS NULL` so the
--     drain SELECT is index-backed.
--   * The daily reaper deletes rows older than 24h that have already
--     been consumed; consumed rows are kept that long as a debugging
--     trail for support.
--
-- See specs/Public/Scheduled-Tasks.md §"Multi-host coordination" for
-- the design rationale.

CREATE TABLE scheduled_tasks_wakeup_signals (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    tenant_id           TEXT NOT NULL,
    scheduled_task_id   TEXT,                          -- nullable: global wakeup targets all tasks.
    kind                TEXT NOT NULL,                 -- 'patch' | 'pause' | 'resume' | 'trigger'
    created_at          TEXT NOT NULL,                 -- RFC3339
    consumed_at         TEXT                           -- RFC3339, set when a Runner has observed + acted on the signal.
);

CREATE INDEX ix_st_wakeup_unconsumed
    ON scheduled_tasks_wakeup_signals (tenant_id, created_at)
    WHERE consumed_at IS NULL;
