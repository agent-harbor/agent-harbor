-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The agent-notification queue in the hub's PostgreSQL (FHA-M4,
-- specs/Durable-Execution-State-and-HA.md § 10, FHA-AREQ3): the hub holds no
-- state outside its database, so in the single-owner PostgreSQL mode the
-- queue is no longer per-host state in the daemon's SQLite file.
--
-- * agent_session_events — the PostgreSQL counterpart of the SQLite table as
--   migrations/0003_agent_session_events_retraction_events.sql leaves it (same
--   columns, same meaning, same keys and indexes). `retracted` and the ids are
--   BIGINT so one decoder reads both backends' rows as i64.
--
--   One column has no SQLite counterpart: `seq`, a global identity. The
--   SQLite queue's foreign-write watch finds the rows another connection
--   added by the implicit rowid (src/queue_signal.rs); PostgreSQL has no
--   rowid, and `id` is per session, so `seq` is that monotonic handle. It is
--   assigned at insert, not at commit, and the watch re-reads an overlap for
--   that reason (`ForeignQueueWrites`).
--
-- * agent_session_reader_cursors — the counterpart of
--   migrations/0004_agent_session_reader_cursors.sql: each reader's position
--   and the monitor's presence heartbeat.
--
-- THIS FILE IS IMMUTABLE once landed. Schema changes are appended as new
-- numbered files; the PostgreSQL runner applies it once, by version.

CREATE TABLE IF NOT EXISTS agent_session_events (
    org_id              TEXT NOT NULL,
    session_id          TEXT NOT NULL,
    id                  BIGINT NOT NULL,
    ts                  TEXT NOT NULL,
    kind                TEXT NOT NULL,
    severity            TEXT NOT NULL,
    source              TEXT NOT NULL,
    summary             TEXT NOT NULL,
    follow_up           TEXT,
    trust               TEXT NOT NULL,
    correlation_id      TEXT,
    retracted           BIGINT NOT NULL DEFAULT 0,
    supersedes          BIGINT,
    seq                 BIGINT GENERATED ALWAYS AS IDENTITY,
    PRIMARY KEY (org_id, session_id, id)
);

CREATE UNIQUE INDEX IF NOT EXISTS agent_session_events_correlation
    ON agent_session_events (org_id, session_id, kind, correlation_id)
    WHERE correlation_id IS NOT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS agent_session_events_seq
    ON agent_session_events (seq);

CREATE TABLE IF NOT EXISTS agent_session_reader_cursors (
    org_id              TEXT NOT NULL,
    session_id          TEXT NOT NULL,
    reader              TEXT NOT NULL,
    last_id             BIGINT NOT NULL DEFAULT 0,
    updated_at          TEXT NOT NULL,
    PRIMARY KEY (org_id, session_id, reader)
);
