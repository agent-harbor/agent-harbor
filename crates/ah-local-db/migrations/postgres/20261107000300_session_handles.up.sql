-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Session-Handles.md; milestone M2).
--
-- Hosted posture (Hosted-Tenant-Isolation.md): in this version only SQLite
-- stores claim handles (single-user daemons and hubs), so no hosted serving
-- path reads or writes this table; `ah-migrate` converges it to the forced
-- tenant floor on `org_id` with no serving principal holding any authority on
-- it. Serving it on the hosted plane is milestone M7 (configured scopes).

CREATE TABLE session_handles (
    id             bigserial NOT NULL,
    org_id         text NOT NULL,
    session_id     text NOT NULL,
    scope_kind     text NOT NULL,
    qualifier      text NOT NULL,
    name           text NOT NULL,
    origin         text NOT NULL,
    bound_at       text NOT NULL,
    released_at    text,
    release_reason text,
    CONSTRAINT session_handles_pkey PRIMARY KEY (id),
    CONSTRAINT session_handles_session_id_fkey FOREIGN KEY (session_id)
        REFERENCES sessions(id) ON DELETE CASCADE,
    CONSTRAINT session_handles_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT session_handles_scope_kind_check
        CHECK (scope_kind IN ('host', 'workspace', 'project', 'org')),
    CONSTRAINT session_handles_qualifier_check CHECK (length(qualifier) > 0),
    CONSTRAINT session_handles_name_check CHECK (length(name) BETWEEN 1 AND 64),
    CONSTRAINT session_handles_origin_check CHECK (origin IN ('requested', 'generated')),
    CONSTRAINT session_handles_release_reason_check
        CHECK (release_reason IN ('replaced', 'holder_ended', 'renamed')),
    CONSTRAINT session_handles_released_check
        CHECK ((released_at IS NULL) = (release_reason IS NULL))
);

CREATE UNIQUE INDEX idx_session_handles_current_name
    ON session_handles USING btree (org_id, scope_kind, qualifier, name)
    WHERE released_at IS NULL;

CREATE UNIQUE INDEX idx_session_handles_current_session
    ON session_handles USING btree (session_id)
    WHERE released_at IS NULL;

CREATE INDEX idx_session_handles_name
    ON session_handles USING btree (org_id, name);
