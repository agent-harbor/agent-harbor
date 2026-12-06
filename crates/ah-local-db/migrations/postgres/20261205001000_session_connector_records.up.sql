-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (a session's registered trust class, grant marker and
-- frozen connector binding list, insert-only). Integers are `bigint`, the
-- type the SQLite INTEGER values decode to through the `Any` driver.
--
-- Hosted posture (Hosted-Tenant-Isolation.md, class U): the record is read
-- only by the approved-call executor of connector proposals, a
-- single-operator feature (a multi-tenant server answers 404 on every
-- proposal route), so no hosted serving path reads or writes it; `ah-migrate`
-- converges it to the forced tenant floor on `org_id` with no serving
-- principal holding any authority on it.

CREATE TABLE session_connector_records (
    session_id        text NOT NULL,
    org_id            text NOT NULL,
    trust_class       text NOT NULL,
    third_party_grant bigint NOT NULL,
    bindings          text NOT NULL,
    registered_at     text NOT NULL,
    CONSTRAINT session_connector_records_pkey PRIMARY KEY (session_id),
    CONSTRAINT session_connector_records_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT session_connector_records_trust_class_check
        CHECK (trust_class IN ('trusted-local', 'third-party-no-store')),
    CONSTRAINT session_connector_records_third_party_grant_check
        CHECK (third_party_grant IN (0, 1))
);
