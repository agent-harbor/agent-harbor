-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (the cloud-session watcher's state, CLD-M4). Times and
-- sequences are `bigint`, the type the SQLite INTEGER values decode to through
-- the `Any` driver; `silent_published` is a `bigint` 0/1 for the same reason.
--
-- Hosted posture: the watcher runs on a device, against the CLI's own
-- database, and no hosted serving path reads or writes these tables;
-- `ah-migrate` converges them to the forced tenant floor with no serving
-- authority (`UNSERVED_TENANT_TABLES`; specs/Hosted-Tenant-Isolation.md).

CREATE TABLE cloud_session_watch (
    org_id                text NOT NULL,
    session_id            text NOT NULL,
    published_state       text,
    published_key         text NOT NULL DEFAULT '',
    last_event_at_ms      bigint,
    running_seen_ms       bigint,
    silent_published      bigint NOT NULL DEFAULT 0,
    follow_up_reset_ms    bigint,
    auto_answered_request text NOT NULL DEFAULT '',
    updated_at_ms         bigint NOT NULL,
    CONSTRAINT cloud_session_watch_pkey PRIMARY KEY (org_id, session_id),
    CONSTRAINT cloud_session_watch_session_id_check CHECK (length(session_id) BETWEEN 5 AND 128),
    CONSTRAINT cloud_session_watch_state_check CHECK (published_state IS NULL OR
        published_state IN ('running', 'waiting-approval', 'waiting-limit', 'waiting-github',
        'idle', 'finished', 'archived', 'failed', 'unknown')),
    CONSTRAINT cloud_session_watch_silent_check CHECK (silent_published IN (0, 1))
);

CREATE TABLE cloud_session_events (
    seq        bigserial NOT NULL,
    org_id     text NOT NULL,
    kind       text NOT NULL,
    session_id text,
    batch_id   text,
    dedupe_key text,
    at_ms      bigint NOT NULL,
    body       text NOT NULL,
    CONSTRAINT cloud_session_events_pkey PRIMARY KEY (seq),
    CONSTRAINT cloud_session_events_kind_check CHECK (length(kind) BETWEEN 1 AND 64),
    CONSTRAINT cloud_session_events_dedupe_key UNIQUE (org_id, dedupe_key)
);

CREATE INDEX cloud_session_events_by_org ON cloud_session_events (org_id, seq);

CREATE TABLE cloud_event_sink_checkpoints (
    org_id        text NOT NULL,
    sink          text NOT NULL,
    delivered_seq bigint NOT NULL,
    updated_at_ms bigint NOT NULL,
    CONSTRAINT cloud_event_sink_checkpoints_pkey PRIMARY KEY (org_id, sink),
    CONSTRAINT cloud_event_sink_checkpoints_sink_check CHECK (length(sink) BETWEEN 1 AND 64),
    CONSTRAINT cloud_event_sink_checkpoints_seq_check CHECK (delivered_seq >= 0)
);
