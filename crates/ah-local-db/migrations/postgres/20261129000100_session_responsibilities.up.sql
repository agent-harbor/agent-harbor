-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Session-Handles.md SH-AREQ9).
--
-- Hosted posture (Hosted-Tenant-Isolation.md): like `session_handles`, only
-- SQLite stores serve responsibility bindings in this version, so no hosted
-- serving path reads or writes this table; `ah-migrate` converges it to the
-- forced tenant floor on `org_id` with no serving principal holding any
-- authority on it, until milestone M7 serves handles on the hosted plane.

CREATE TABLE session_responsibilities (
    org_id    text NOT NULL,
    label     text NOT NULL,
    qualifier text NOT NULL,
    name      text NOT NULL,
    bound_at  text NOT NULL,
    CONSTRAINT session_responsibilities_pkey PRIMARY KEY (org_id, label),
    CONSTRAINT session_responsibilities_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT session_responsibilities_label_check CHECK (length(label) BETWEEN 1 AND 64),
    CONSTRAINT session_responsibilities_qualifier_check CHECK (length(qualifier) > 0),
    CONSTRAINT session_responsibilities_name_check CHECK (length(name) BETWEEN 1 AND 64)
);

CREATE INDEX idx_session_responsibilities_handle
    ON session_responsibilities USING btree (org_id, qualifier, name);
