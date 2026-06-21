-- Durable-Execution-State-and-HA M8 (chunk M8c): the executor event-spool
-- append-ack contract + the data-class drop policy.
--
-- See `specs/Public/Durable-Execution-State-and-HA.md` §4 — the "'Events
-- buffered' must be bounded AND reuse the existing protocol" subsection — and
-- `specs/Public/Durable-Execution-State-and-HA.milestones.org` M8.
--
-- The M5 `session_events` table is the per-consumer SSE resume cursor (keyed by
-- a monotonic per-session `seq`). M8c adds the durable APPEND STORE that backs
-- the executor→gateway event spool: every event frame carries the canonical
-- identity tuple `(session_id, stream_id, producer_epoch, sequence_number)`,
-- where `producer_epoch` bumps when a session runner is recreated and
-- `sequence_number` is strictly increasing within an epoch. The append store is
-- UNIQUE on the full tuple, so a gateway that persisted a frame but died before
-- acking the executor turns the executor's replay into a deduped no-op (the
-- duplicate INSERT is rejected by the uniqueness constraint, never a second
-- row). This is the durability point: gateway memory is NEVER the sole durable
-- copy of an acked event.
--
--   * `event_append_log` — the durable, deduped append store. The gateway
--     appends a frame here (inside a transaction) and returns a CUMULATIVE ack
--     through `sequence_number` to the executor ONLY after this row is durable.
--     The PRIMARY KEY is the full frame-identity tuple, which gives the dedup +
--     uniqueness the replay contract relies on.
--
--   * `event_append_acks` — the durable cumulative ack watermark per
--     `(session_id, stream_id, producer_epoch)`. The gateway advances it after a
--     durable append; the executor reads it on reconnect to resume from
--     `acked_sequence + 1` and to delete its local spool segments past the ack.
--
-- Dialect note: SQLite dialect, run verbatim against PostgreSQL by
-- `sqlx::migrate!`. Timestamps are TEXT (DB-evaluated DB time); epochs /
-- sequence numbers / byte counts are INTEGER. A PostgreSQL-flavoured copy is
-- kept in `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS event_append_log (
    -- The session the frame belongs to.
    session_id      TEXT NOT NULL,
    -- The differentiated stream within the session (pty / events / ahr / …):
    -- PTY data, structured events, and AHR recordings carry distinct
    -- durability/retention rules, never one blob policy.
    stream_id       TEXT NOT NULL,
    -- Bumped when a session runner is recreated, so a frame from a new runner
    -- generation never collides with the old generation's sequence space.
    producer_epoch  INTEGER NOT NULL,
    -- Strictly increasing within (session_id, stream_id, producer_epoch).
    sequence_number INTEGER NOT NULL,
    -- The data class drives the hard-mark drop policy (audit / lifecycle /
    -- command_outcome are NEVER dropped; required recording pauses the session;
    -- best-effort metrics aggregate-or-drop; reconstructable UI is dropped).
    data_class      TEXT NOT NULL,
    -- The event kind + opaque (possibly envelope-encrypted) payload.
    kind            TEXT NOT NULL,
    payload         TEXT,
    -- Byte length of the durable frame (for per-session/per-tenant byte bounds).
    byte_len        INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL,
    -- The full frame-identity tuple is the dedup/uniqueness key (§4).
    PRIMARY KEY (session_id, stream_id, producer_epoch, sequence_number)
);

CREATE INDEX IF NOT EXISTS idx_event_append_log_session
    ON event_append_log(session_id, stream_id);

CREATE TABLE IF NOT EXISTS event_append_acks (
    -- The cumulative-ack key: a producer (session-runner generation) streaming
    -- one stream of one session.
    session_id      TEXT NOT NULL,
    stream_id       TEXT NOT NULL,
    producer_epoch  INTEGER NOT NULL,
    -- The highest sequence_number durably appended + acked to the executor.
    -- The executor resumes from acked_sequence + 1 and deletes spool segments
    -- whose last sequence is <= this value.
    acked_sequence  INTEGER NOT NULL,
    updated_at      TEXT NOT NULL,
    PRIMARY KEY (session_id, stream_id, producer_epoch)
);

-- ===========================================================================
-- Time-partitioning policy for the high-volume append table (M8d, §4)
-- ===========================================================================
--
-- `event_append_log` is the canonical high-volume append table (alongside the
-- usage-event and audit append tables on the same model). §4's read-routing
-- policy requires these tables be **time-partitioned**: bounded per-partition
-- size keeps vacuum/bloat in budget, lets old partitions detach + drop as a
-- metadata-only operation for retention, and lets the stale-tolerant history
-- read (`EventAppendStore::read_history_after`) prune to recent partitions.
--
-- The production HA database materializes this as PostgreSQL declarative RANGE
-- partitioning on `created_at` (e.g. one partition per UTC day or week, created
-- ahead of time by a maintenance job and detached past the retention horizon).
-- The portable `Any`-driver schema above keeps a single physical table so the
-- exact same store code runs over SQLite (local single-node, where partitioning
-- is a no-op) and PostgreSQL; the HA operator applies the partitioning overlay
-- below as an idempotent DO-block when the table is empty at first boot.
--
-- This block is written defensively so it is a no-op on any deployment that
-- already has data (re-partitioning a populated table is an operator-run
-- migration, not an online auto-step) and on SQLite (where the `Any` migrator
-- simply executes the CREATE TABLEs above and ignores PG-only DO blocks via the
-- separate SQLite migration set). Partition maintenance (roll-forward + detach)
-- is performed by the reconciler/maintenance worker, not in this migration.
--
-- NOTE: the DO block is intentionally NOT executed automatically here to keep
-- the first-boot path identical across both dialects and to avoid converting an
-- already-created table; it documents the canonical partitioning definition the
-- HA profile applies. See specs/Public/Durable-Execution-State-and-HA.md §4.
--
--   -- Canonical HA partitioning (operator-applied on an empty table):
--   --   CREATE TABLE event_append_log (... same columns ...,
--   --       PRIMARY KEY (session_id, stream_id, producer_epoch,
--   --                    sequence_number, created_at))
--   --     PARTITION BY RANGE (created_at);
--   --   CREATE TABLE event_append_log_p2026_06_21
--   --     PARTITION OF event_append_log
--   --     FOR VALUES FROM ('2026-06-21') TO ('2026-06-22');
--   --   ... one partition per day, rolled forward + detached by the
--   --       maintenance worker past the retention horizon.
