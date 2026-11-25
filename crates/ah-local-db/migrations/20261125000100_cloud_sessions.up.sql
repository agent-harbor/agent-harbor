-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The cloud-session registry (specs/3rd-Party-Agents/Claude-Code-Web.md
-- § "Registry (CLD-AREQ1)"; milestone CLD-M2 of
-- milestones/2026-11-19-Cloud-Sessions.milestones.org).
--
-- One row per (org_id, session_id): one Claude Code for web session. The same
-- table is the CLI's local fallback (in its own state.db) and the hub's store
-- (served as /api/v1/cloud-sessions). A row is written only through the
-- record's merge rule (`ah_domain_types::cloud_session::merge_cloud_session`:
-- launch facts set once, a conflict refused and nothing written, observed facts
-- from the higher (last_event_seq, observed_at_ms), branches the union),
-- applied by `ah_local_db::CloudSessionStore` inside the transaction that holds
-- the row. `branches` is a JSON array of strings, sorted and unique. Times are
-- Unix milliseconds; `updated_at_ms` is when this database stored the row.
-- `shared` is used by the device copy only: 0 while the row holds a change the
-- hub has not acknowledged, 1 once it has (the hub's own rows keep 1). No
-- column holds secret material.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no earlier build reads.
CREATE TABLE cloud_sessions (
    org_id TEXT NOT NULL,
    session_id TEXT NOT NULL CHECK (length(session_id) BETWEEN 5 AND 128),
    url TEXT NOT NULL DEFAULT '',
    account TEXT NOT NULL DEFAULT '',
    repo TEXT NOT NULL DEFAULT '',
    revision TEXT NOT NULL DEFAULT '',
    branches TEXT NOT NULL DEFAULT '[]',
    batch_id TEXT NOT NULL DEFAULT '',
    task_key TEXT NOT NULL DEFAULT '',
    launch_host TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL CHECK (state IN ('running', 'waiting-approval', 'waiting-limit',
        'waiting-github', 'idle', 'finished', 'archived', 'failed', 'unknown')),
    state_detail TEXT NOT NULL DEFAULT '',
    worker_status TEXT NOT NULL DEFAULT '',
    status_line TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER,
    last_event_at_ms INTEGER,
    observed_at_ms INTEGER NOT NULL,
    last_event_seq INTEGER,
    shared INTEGER NOT NULL DEFAULT 1 CHECK (shared IN (0, 1)),
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, session_id)
);

CREATE INDEX cloud_sessions_by_account ON cloud_sessions (org_id, account);
CREATE INDEX cloud_sessions_by_batch ON cloud_sessions (org_id, batch_id);
