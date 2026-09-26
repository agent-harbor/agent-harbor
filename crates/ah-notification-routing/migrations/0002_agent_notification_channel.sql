-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Agent Notification Channel, milestone M1.
--
-- See specs/Agent-Notification-Channel.md.  Two changes land together
-- because they are two halves of one contract — an event's trust label has
-- to survive the router as well as the queue, or the label is only as
-- trustworthy as the shortest path it travels:
--
--   notifications.trust      — Substrate | External.  Whether Agent Harbor
--                              generated the notification's text or it
--                              quotes something from outside the
--                              substrate (a PR title, a webhook body, a
--                              chat message, another tenant's session).
--                              The default is `external` rather than
--                              `substrate` deliberately: a row written by
--                              a producer that has not been audited for
--                              external content is exactly the case
--                              § Security says must be treated as hostile
--                              input, so the schema fails closed.
--
--   agent_session_events     — the per-session, append-only queue of typed
--                              events with monotonic ids that every reader
--                              of the channel shares (`ah agent monitor`
--                              in M2 is one reader of these rows, not the
--                              primitive).  Persisted rather than
--                              in-memory so a reader attaching after an
--                              event was produced still sees it, which is
--                              what makes `--since` replay and the
--                              distinction between "quiet" and "I missed
--                              it" possible.
--
-- THIS FILE IS IMMUTABLE. Schema changes are appended as new numbered
-- files (0003_...); the ah-local-db `migration_policy` test pins its
-- SHA-384 and the pre-commit hook refuses edits.

ALTER TABLE notifications ADD COLUMN trust TEXT NOT NULL DEFAULT 'external';

CREATE TABLE IF NOT EXISTS agent_session_events (
    -- Tenant scope.  Every read filters on it: the queue never learns its
    -- target from the content it is asked to store.
    org_id              TEXT NOT NULL,
    -- The agent session whose reader drains this queue.
    session_id          TEXT NOT NULL,
    -- Monotonic per-session event id, starting at 1.  `0` is reserved as
    -- the "I have seen nothing" sentinel a reader passes to read-from.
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
    PRIMARY KEY (session_id, id)
);

-- The reader's query: everything after id K for one session, in id order.
CREATE INDEX IF NOT EXISTS agent_session_events_reader
    ON agent_session_events (org_id, session_id, id);

-- One entry per (session, kind, correlation): the constraint that makes
-- coalescing a property of the schema rather than of the code path that
-- happens to run.
CREATE UNIQUE INDEX IF NOT EXISTS agent_session_events_correlation
    ON agent_session_events (org_id, session_id, kind, correlation_id)
    WHERE correlation_id IS NOT NULL;
