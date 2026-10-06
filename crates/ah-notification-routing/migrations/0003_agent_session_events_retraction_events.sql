-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Agent Notification Channel, milestone M1 remediation.
--
-- See specs/Agent-Notification-Channel.md.  Two defects of the 0002 schema
-- are fixed together because both are properties of the same table and a
-- SQLite primary-key change means rebuilding it anyway:
--
--   supersedes            — § "The sink" says `supports_retraction: true —
--                           a retraction is itself an event, carrying the
--                           superseded event's id`.  0002 had no way to say
--                           that: retraction only flipped `retracted` on the
--                           original row, which a reader that had already
--                           drained that id never revisits.  The retraction
--                           is now appended as its own row at the tail of the
--                           id sequence, naming the superseded id here, so it
--                           reaches a reader that has already acted.  NULL on
--                           every ordinary event.
--
--   PRIMARY KEY           — 0002 keyed the table by (session_id, id), i.e. the
--                           per-session id space was shared by every
--                           organization.  Whichever organization reached a
--                           session id first owned it: the append path had to
--                           refuse a second organization outright, which made
--                           a session id from one organization usable to deny
--                           another's queue (and made the id a reader resumes
--                           from depend on a sibling tenant's traffic).  The
--                           key is now (org_id, session_id, id), so a session
--                           id is only ever interpreted *within its own
--                           organization* — the isolation § Security
--                           requires, structurally rather than by a
--                           first-writer-wins guard.
--
-- THIS FILE IS IMMUTABLE. Schema changes are appended as new numbered
-- files (0004_...); the ah-local-db `migration_policy` test pins its
-- SHA-384 and the pre-commit hook refuses edits.

-- The indexes are attached to the table by name, and `ALTER TABLE ... RENAME`
-- carries them along, so they are dropped before the rebuild and recreated
-- after it rather than colliding with their own names.
DROP INDEX IF EXISTS agent_session_events_reader;
DROP INDEX IF EXISTS agent_session_events_correlation;

ALTER TABLE agent_session_events RENAME TO agent_session_events_pre_0003;

CREATE TABLE agent_session_events (
    -- Tenant scope.  Every read filters on it, and it is now part of the
    -- primary key: two organizations may hold the same session id, and
    -- neither can observe or disturb the other's rows.
    org_id              TEXT NOT NULL,
    -- The agent session whose reader drains this queue.
    session_id          TEXT NOT NULL,
    -- Monotonic event id per (org_id, session_id), starting at 1.  `0` is
    -- reserved as the "I have seen nothing" sentinel a reader passes to
    -- read-from.
    id                  INTEGER NOT NULL,
    ts                  TEXT NOT NULL,
    -- Dotted kind, e.g. `session.finished`.  Admitted only when the
    -- default-deny allowlist registers it in one of the three classes.
    kind                TEXT NOT NULL,
    severity            TEXT NOT NULL,           -- info|warning|error
    source              TEXT NOT NULL,           -- e.g. executor:builder-02
    summary             TEXT NOT NULL,
    -- The command that turns this event into detail.
    follow_up           TEXT,
    trust               TEXT NOT NULL,           -- substrate|external
    -- Coalescing key, reusing the router's level-triggered field rather
    -- than a second mechanism.
    correlation_id      TEXT,
    -- Set when the condition the entry mirrored has resolved.  The entry
    -- is still returned to a reader that had not seen it, marked, so the
    -- reader skips acting rather than discovering the condition is gone by
    -- acting on it.
    retracted           INTEGER NOT NULL DEFAULT 0,
    -- The id, within the same (org_id, session_id) queue, that this event
    -- retracts.  NULL on every event that is not a retraction.
    supersedes          INTEGER,
    PRIMARY KEY (org_id, session_id, id)
);

INSERT INTO agent_session_events (
    org_id, session_id, id, ts, kind, severity, source, summary,
    follow_up, trust, correlation_id, retracted, supersedes
)
SELECT
    org_id, session_id, id, ts, kind, severity, source, summary,
    follow_up, trust, correlation_id, retracted, NULL
FROM agent_session_events_pre_0003;

DROP TABLE agent_session_events_pre_0003;

-- The reader's query: everything after id K for one session of one
-- organization, in id order.
CREATE INDEX IF NOT EXISTS agent_session_events_reader
    ON agent_session_events (org_id, session_id, id);

-- One entry per (organization, session, kind, correlation): the constraint
-- that makes coalescing a property of the schema rather than of the code path
-- that happens to run.
CREATE UNIQUE INDEX IF NOT EXISTS agent_session_events_correlation
    ON agent_session_events (org_id, session_id, kind, correlation_id)
    WHERE correlation_id IS NOT NULL;
