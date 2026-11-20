-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The persisted per-session wait state (specs/Session-Activity-States.md;
-- design note "a session's wait state from live signals, persisted per
-- session" §6.2, milestone M1).
--
-- One row per session: what the inbox, the session list and the session
-- detail will all read, so that they agree by construction and no read
-- replays a history. The REST server writes the row in the same transaction
-- as the session event that changed it (`ah_local_db::SessionEventHook`), or
-- right after a recording frame it stores outside SQL; the projection is
-- computed once, at write time (`ah_rest_server::wait_state`).
--
-- * The projection: `state`, `state_source`, `state_since` (ms),
--   `needs_input` (0/1), and for a wait its `kind` (snake case),
--   `entered_at` (RFC 3339, the inbox item id's time), `question`,
--   `request_id` and `budget` (JSON); `counts` and `unobservable` (JSON) of
--   the last published state; `sources` (JSON, filled from M3).
-- * `status`: the session status the row was projected with. Readers copy
--   the row and never re-apply a status.
-- * `fold` and `fold_version`: the JSON fold the next event is applied to,
--   and the version of the fold's rules that wrote it.
-- * `origin`: `live` (born with its session, complete), `backfill` (built
--   from a replay) or `partial` (made by a live event with no base; the
--   backfill rebuilds it).
-- * `store_seq` and `recording_seq`: the high-water marks of the two event
--   streams applied (`session_events.seq`, and the recording's event index
--   plus one). An event at or below its stream's mark is ignored, so a
--   replayed or out-of-order upload never moves the row backwards.
-- * `route`, `alive`, `runner_lease_until`, `manager_due_at`: the liveness
--   lease and routing of milestone M2, created now and written as NULL.
--
-- No foreign key to `sessions`: a recording-only session has no store row.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): a new table and indexes on it. A build before this migration does
-- not know the table and writes no rows; the backfill of the next build that
-- does rebuilds them.

CREATE TABLE session_wait_state (
    session_id         TEXT PRIMARY KEY NOT NULL,
    org_id             TEXT,
    team_id            TEXT,
    state              TEXT,
    state_source       TEXT,
    state_since        INTEGER,
    needs_input        INTEGER NOT NULL DEFAULT 0,
    kind               TEXT,
    entered_at         TEXT,
    question           TEXT,
    request_id         TEXT,
    budget             TEXT,
    counts             TEXT,
    unobservable       TEXT,
    sources            TEXT,
    status             TEXT,
    fold               TEXT NOT NULL,
    fold_version       INTEGER NOT NULL,
    origin             TEXT NOT NULL,
    store_seq          INTEGER NOT NULL DEFAULT 0,
    recording_seq      INTEGER NOT NULL DEFAULT 0,
    route              TEXT,
    alive              INTEGER,
    runner_lease_until TEXT,
    manager_due_at     TEXT,
    updated_at         TEXT NOT NULL
);

-- The inbox's candidates: the waiting sessions of an organization, oldest
-- wait first.
CREATE INDEX idx_session_wait_state_waiting
    ON session_wait_state (org_id, needs_input, entered_at);

-- Sessions by state.
CREATE INDEX idx_session_wait_state_state
    ON session_wait_state (state);

-- The backfill's rows to rebuild (`partial`).
CREATE INDEX idx_session_wait_state_origin
    ON session_wait_state (origin);
