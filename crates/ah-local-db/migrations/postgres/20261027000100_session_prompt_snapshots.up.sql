-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Per-session prompt snapshots. The PostgreSQL half of the SQLite migration
-- of the same version; see that file for the model. Snapshots are written by
-- the local task executor, which a hosted deployment does not run (hosted
-- sessions are placed on organization executors), so no hosted serving path
-- reads or writes the table and `ah-migrate` converges it to the forced
-- tenant floor with no serving authority (`UNSERVED_TENANT_TABLES`;
-- specs/Hosted-Tenant-Isolation.md).

CREATE TABLE session_prompt_snapshots (
    session_id    text NOT NULL,
    org_id        text NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    role          text NOT NULL,
    system_sha256 text NOT NULL,
    snapshot      text NOT NULL,
    created_at    bigint NOT NULL,
    CONSTRAINT session_prompt_snapshots_pkey PRIMARY KEY (session_id),
    CONSTRAINT session_prompt_snapshots_system_sha256_check CHECK (length(system_sha256) = 64)
);

CREATE INDEX idx_session_prompt_snapshots_org
    ON session_prompt_snapshots USING btree (org_id);
