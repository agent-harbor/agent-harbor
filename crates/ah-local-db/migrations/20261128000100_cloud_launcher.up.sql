-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The cloud-session launcher's records (specs/3rd-Party-Agents/Claude-Code-Web.md
-- § "Design: preflight, launcher and depletion policy (CLD-M3)"; milestone
-- CLD-M3 of milestones/2026-11-19-Cloud-Sessions.milestones.org).
--
-- * `cloud_account_records`: preflight results (`kind` 'preflight', one row per
--   (account, host)) and usage readings (`kind` 'usage', one row per account,
--   host ''). The same table is the CLI's copy and the hub's (shared through
--   /api/v1/cloud-sessions, § "Records in the registry"). A row is written only
--   through `ah_domain_types::cloud_account::merge_account_record` (the copy
--   with the higher `at_ms` wins, a tie broken by its canonical JSON), applied
--   by `ah_local_db::CloudAccountRecordStore` inside its transaction. `body` is
--   the record's canonical JSON. `shared` is used by the device copy only, as
--   in `cloud_sessions`.
-- * `cloud_launches`: the host gate's own log of `ah cloud launch` (§ "Device
--   tables"): when each launch started and ended on this host, its outcome,
--   and the seven-day reading it was decided by (for calibrating the session
--   share). The hub does not serve it.
--
-- Times are Unix milliseconds. No column holds secret material. Backward
-- compatible within the lineage (docs/Database-Migrations.md rule 8): new
-- tables no earlier build reads.
CREATE TABLE cloud_account_records (
    org_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('preflight', 'usage')),
    account TEXT NOT NULL CHECK (length(account) BETWEEN 1 AND 64),
    host TEXT NOT NULL DEFAULT '',
    at_ms INTEGER NOT NULL CHECK (at_ms >= 0),
    body TEXT NOT NULL,
    shared INTEGER NOT NULL DEFAULT 1 CHECK (shared IN (0, 1)),
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, kind, account, host)
);

CREATE TABLE cloud_launches (
    launch_id INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id TEXT NOT NULL,
    host TEXT NOT NULL,
    account TEXT NOT NULL,
    batch_id TEXT NOT NULL DEFAULT '',
    task_key TEXT NOT NULL DEFAULT '',
    repo TEXT NOT NULL DEFAULT '',
    revision TEXT NOT NULL DEFAULT '',
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER,
    outcome TEXT NOT NULL DEFAULT 'running' CHECK (outcome IN ('running', 'launched',
        'failed')),
    session_id TEXT NOT NULL DEFAULT '',
    detail TEXT NOT NULL DEFAULT '',
    usage_observed_at_ms INTEGER,
    usage_utilization REAL,
    usage_resets_at_ms INTEGER
);

CREATE INDEX cloud_launches_by_host ON cloud_launches (org_id, host, started_at_ms);
CREATE INDEX cloud_launches_by_account ON cloud_launches (org_id, account, started_at_ms);
