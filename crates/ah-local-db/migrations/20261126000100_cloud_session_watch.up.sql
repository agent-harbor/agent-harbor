-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The cloud-session watcher's own state (specs/3rd-Party-Agents/Claude-Code-Web.md
-- § "Design: events and waiting states (CLD-M4)"; milestone CLD-M4 of
-- milestones/2026-11-19-Cloud-Sessions.milestones.org).
--
-- `ah cloud watch` compares each session it reads with the state it last
-- PUBLISHED, never with the registry (`cloud_sessions`), which other commands
-- write too:
--
-- * `cloud_session_watch`: one row per (org_id, session_id): the published
--   state and its key (the pending request of an approval), the newest
--   `last_event_at` seen, the start of the current running stretch and whether
--   its silence was published, the reset time of the last limit follow-up, and
--   the request last answered under an `auto` approval rule.
-- * `cloud_session_events`: the event log, in `seq` order. `body` is the
--   event's JSON (`ah_claude_cloud::watch::CloudEvent`), fitted like a
--   registry field: no column holds secret material. `dedupe_key`, when not
--   NULL, makes an event published once (a batch's completion per member
--   count); NULLs never collide.
-- * `cloud_event_sink_checkpoints`: per sink (`coordinator`, `attention`), the
--   highest `seq` delivered.
--
-- Times are Unix milliseconds. Backward compatible within the lineage
-- (docs/Database-Migrations.md rule 8): new tables no earlier build reads.
CREATE TABLE cloud_session_watch (
    org_id TEXT NOT NULL,
    session_id TEXT NOT NULL CHECK (length(session_id) BETWEEN 5 AND 128),
    published_state TEXT CHECK (published_state IS NULL OR published_state IN ('running',
        'waiting-approval', 'waiting-limit', 'waiting-github', 'idle', 'finished', 'archived',
        'failed', 'unknown')),
    published_key TEXT NOT NULL DEFAULT '',
    last_event_at_ms INTEGER,
    running_seen_ms INTEGER,
    silent_published INTEGER NOT NULL DEFAULT 0 CHECK (silent_published IN (0, 1)),
    follow_up_reset_ms INTEGER,
    auto_answered_request TEXT NOT NULL DEFAULT '',
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, session_id)
);

CREATE TABLE cloud_session_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (length(kind) BETWEEN 1 AND 64),
    session_id TEXT,
    batch_id TEXT,
    dedupe_key TEXT,
    at_ms INTEGER NOT NULL,
    body TEXT NOT NULL,
    UNIQUE (org_id, dedupe_key)
);

CREATE INDEX cloud_session_events_by_org ON cloud_session_events (org_id, seq);

CREATE TABLE cloud_event_sink_checkpoints (
    org_id TEXT NOT NULL,
    sink TEXT NOT NULL CHECK (length(sink) BETWEEN 1 AND 64),
    delivered_seq INTEGER NOT NULL CHECK (delivered_seq >= 0),
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, sink)
);
