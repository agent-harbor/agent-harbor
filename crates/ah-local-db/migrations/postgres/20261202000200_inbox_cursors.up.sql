-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (the inbox cursors, milestone FES-M13). Integers are
-- `bigint`, the type the SQLite INTEGER values decode to through the `Any`
-- driver.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): no hosted serving path reads
-- or writes this table. The cursors walk the inbox, which a multi-tenant
-- server reads from `session_wait_state`, itself unserved; the cursor routes
-- answer 404 on a multi-tenant server. `ah-migrate` converges the table to
-- the forced tenant floor on `org_id` with no serving principal holding any
-- authority on it (`UNSERVED_TENANT_TABLES`).

CREATE TABLE inbox_cursors (
    org_id        text NOT NULL,
    owner_user_id text NOT NULL,
    name          text NOT NULL,
    item_id       text,
    visited       text NOT NULL,
    lap_start     bigint NOT NULL,
    version       bigint NOT NULL,
    updated_at    bigint NOT NULL,
    CONSTRAINT inbox_cursors_pkey PRIMARY KEY (org_id, owner_user_id, name),
    CONSTRAINT inbox_cursors_name_check CHECK (length(name) BETWEEN 1 AND 64),
    CONSTRAINT inbox_cursors_lap_start_check CHECK (lap_start >= 0),
    CONSTRAINT inbox_cursors_version_check CHECK (version >= 0)
);
