-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Deletions of direct sessions that their origin has not acknowledged yet:
-- the PostgreSQL twin of the SQLite migration of the same version, which
-- says why the table exists.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): only a single-user server
-- serves the reverse stream and keeps these rows, so no hosted serving path
-- reads or writes this table; `ah-migrate` converges it to the forced tenant
-- floor on `org_id` with no serving principal holding any authority on it.
CREATE TABLE direct_session_deletions (
    org_id           text NOT NULL,
    session_id       text NOT NULL,
    origin_device_id text NOT NULL,
    deleted_at       text NOT NULL,
    CONSTRAINT direct_session_deletions_pkey PRIMARY KEY (org_id, session_id),
    CONSTRAINT direct_session_deletions_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT direct_session_deletions_session_id_check CHECK (length(session_id) > 0),
    CONSTRAINT direct_session_deletions_origin_device_id_check
        CHECK (length(origin_device_id) > 0)
);

CREATE INDEX idx_direct_session_deletions_origin
    ON direct_session_deletions USING btree (org_id, origin_device_id);
