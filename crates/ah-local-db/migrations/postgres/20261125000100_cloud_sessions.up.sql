-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (the cloud-session registry, CLD-AREQ1). Times and the
-- event sequence are `bigint`, the type the SQLite INTEGER values decode to
-- through the `Any` driver; `shared` is a `bigint` 0/1 for the same reason.
--
-- Hosted posture: like the account standings, no hosted serving path reads or
-- writes it (the routes are mounted on the open server only); `ah-migrate`
-- converges it to the forced tenant floor with no serving authority
-- (`UNSERVED_TENANT_TABLES`; specs/Hosted-Tenant-Isolation.md).

CREATE TABLE cloud_sessions (
    org_id           text NOT NULL,
    session_id       text NOT NULL,
    url              text NOT NULL DEFAULT '',
    account          text NOT NULL DEFAULT '',
    repo             text NOT NULL DEFAULT '',
    revision         text NOT NULL DEFAULT '',
    branches         text NOT NULL DEFAULT '[]',
    batch_id         text NOT NULL DEFAULT '',
    task_key         text NOT NULL DEFAULT '',
    launch_host      text NOT NULL DEFAULT '',
    state            text NOT NULL,
    state_detail     text NOT NULL DEFAULT '',
    worker_status    text NOT NULL DEFAULT '',
    status_line      text NOT NULL DEFAULT '',
    title            text NOT NULL DEFAULT '',
    created_at_ms    bigint,
    last_event_at_ms bigint,
    observed_at_ms   bigint NOT NULL,
    last_event_seq   bigint,
    shared           bigint NOT NULL DEFAULT 1,
    updated_at_ms    bigint NOT NULL,
    CONSTRAINT cloud_sessions_pkey PRIMARY KEY (org_id, session_id),
    CONSTRAINT cloud_sessions_session_id_check CHECK (length(session_id) BETWEEN 5 AND 128),
    CONSTRAINT cloud_sessions_state_check CHECK (state IN ('running', 'waiting-approval',
        'waiting-limit', 'waiting-github', 'idle', 'finished', 'archived', 'failed', 'unknown')),
    CONSTRAINT cloud_sessions_shared_check CHECK (shared IN (0, 1))
);

CREATE INDEX cloud_sessions_by_account ON cloud_sessions (org_id, account);
CREATE INDEX cloud_sessions_by_batch ON cloud_sessions (org_id, batch_id);
