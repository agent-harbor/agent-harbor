-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The cloud-session launcher's records (specs/3rd-Party-Agents/Claude-Code-Web.md
-- § "Design: preflight, launcher and depletion policy (CLD-M3)"); the
-- PostgreSQL twin of migrations/20261128000100_cloud_launcher.up.sql, whose
-- header describes the tables.
CREATE TABLE cloud_account_records (
    org_id        text NOT NULL,
    kind          text NOT NULL,
    account       text NOT NULL,
    host          text NOT NULL DEFAULT '',
    at_ms         bigint NOT NULL,
    body          text NOT NULL,
    shared        bigint NOT NULL DEFAULT 1,
    updated_at_ms bigint NOT NULL,
    CONSTRAINT cloud_account_records_pkey PRIMARY KEY (org_id, kind, account, host),
    CONSTRAINT cloud_account_records_kind_check CHECK (kind IN ('preflight', 'usage')),
    CONSTRAINT cloud_account_records_account_check CHECK (length(account) BETWEEN 1 AND 64),
    CONSTRAINT cloud_account_records_at_check CHECK (at_ms >= 0),
    CONSTRAINT cloud_account_records_shared_check CHECK (shared IN (0, 1))
);

CREATE TABLE cloud_launches (
    launch_id            bigserial NOT NULL,
    org_id               text NOT NULL,
    host                 text NOT NULL,
    account              text NOT NULL,
    batch_id             text NOT NULL DEFAULT '',
    task_key             text NOT NULL DEFAULT '',
    repo                 text NOT NULL DEFAULT '',
    revision             text NOT NULL DEFAULT '',
    started_at_ms        bigint NOT NULL,
    finished_at_ms       bigint,
    outcome              text NOT NULL DEFAULT 'running',
    session_id           text NOT NULL DEFAULT '',
    detail               text NOT NULL DEFAULT '',
    usage_observed_at_ms bigint,
    usage_utilization    double precision,
    usage_resets_at_ms   bigint,
    CONSTRAINT cloud_launches_pkey PRIMARY KEY (launch_id),
    CONSTRAINT cloud_launches_outcome_check CHECK (outcome IN ('running', 'launched', 'failed'))
);

CREATE INDEX cloud_launches_by_host ON cloud_launches (org_id, host, started_at_ms);
CREATE INDEX cloud_launches_by_account ON cloud_launches (org_id, account, started_at_ms);
