-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Interactive-Login-Requests.md APR-AREQ12).
--
-- Hosted posture (Hosted-Tenant-Isolation.md, class R): every row belongs to
-- one organization. `ah-migrate` converges the relation to the forced tenant
-- floor on `org_id` with request SELECT, INSERT and UPDATE: the front-end
-- routes enrol one (INSERT), read an organization's front-ends (SELECT) and
-- record a decision or revoke one (UPDATE), each in the organization's signed
-- tenant transaction. Nothing deletes a front-end (a revoked one stays on
-- record), so the request role gets no DELETE. The text key has no sequence.

CREATE TABLE approval_front_ends (
    org_id       text NOT NULL,
    name         text NOT NULL,
    public_key   text NOT NULL,
    enrolled_by  text NOT NULL,
    enrolled_at  text NOT NULL,
    last_used_at text,
    revoked_at   text,
    CONSTRAINT approval_front_ends_pkey PRIMARY KEY (org_id, name),
    CONSTRAINT approval_front_ends_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT approval_front_ends_name_check CHECK (length(name) > 0),
    CONSTRAINT approval_front_ends_public_key_check CHECK (length(public_key) > 0),
    CONSTRAINT approval_front_ends_enrolled_by_check CHECK (length(enrolled_by) > 0)
);
