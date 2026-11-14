-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Auto-Daemonization.md § AHR streaming upstream; M20).
--
-- Hosted posture (Hosted-Tenant-Isolation.md): the registration route is
-- served by single-user servers only, so no hosted serving path reads or
-- writes this table; `ah-migrate` converges it to the forced tenant floor on
-- `org_id` with no serving principal holding any authority on it.

CREATE TABLE direct_sessions (
    session_id       text NOT NULL,
    org_id           text NOT NULL,
    origin_device_id text NOT NULL,
    agent            text,
    registered_at    text NOT NULL,
    updated_at       text NOT NULL,
    CONSTRAINT direct_sessions_pkey PRIMARY KEY (session_id),
    CONSTRAINT direct_sessions_session_id_fkey FOREIGN KEY (session_id)
        REFERENCES sessions(id) ON DELETE CASCADE,
    CONSTRAINT direct_sessions_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT direct_sessions_origin_device_id_check CHECK (length(origin_device_id) > 0)
);

CREATE INDEX idx_direct_sessions_origin
    ON direct_sessions USING btree (org_id, origin_device_id);
