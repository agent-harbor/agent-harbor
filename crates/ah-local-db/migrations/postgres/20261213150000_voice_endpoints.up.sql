-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (the voice endpoint registry: each paired endpoint's
-- pinned public key, name, surface, room and times).
--
-- Hosted posture (Hosted-Tenant-Isolation.md, class U): voice endpoints are
-- a home hub's devices, and a multi-tenant server answers 404 on every voice
-- endpoint route, so no hosted serving path reads or writes the table;
-- `ah-migrate` converges it to the forced tenant floor on `org_id` with no
-- serving principal holding any authority on it.

CREATE TABLE voice_endpoints (
    endpoint_id  text NOT NULL,
    org_id       text NOT NULL,
    device_name  text NOT NULL,
    public_key   text NOT NULL,
    surface      text NOT NULL,
    room         text NOT NULL,
    paired_at    text NOT NULL,
    last_seen_at text,
    CONSTRAINT voice_endpoints_pkey PRIMARY KEY (endpoint_id),
    CONSTRAINT voice_endpoints_public_key_key UNIQUE (public_key),
    CONSTRAINT voice_endpoints_org_id_check CHECK (length(org_id) > 0)
);

CREATE INDEX voice_endpoints_org_id ON voice_endpoints (org_id);
