-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model: the session connector records keyed by organization and
-- session, and each session's single-use registration token kept as its
-- SHA-256 only.
--
-- Hosted posture (Hosted-Tenant-Isolation.md, class U): like the records, the
-- tokens are used only on a single-operator server (the registration route
-- answers 404 on a multi-tenant one, as every proposal route does), so no
-- hosted serving path reads or writes them; `ah-migrate` converges the table
-- to the forced tenant floor on `org_id` with no serving principal holding any
-- authority on it.

ALTER TABLE session_connector_records
    DROP CONSTRAINT session_connector_records_pkey;
ALTER TABLE session_connector_records
    ADD CONSTRAINT session_connector_records_pkey PRIMARY KEY (org_id, session_id);

CREATE TABLE session_registration_tokens (
    org_id     text NOT NULL,
    session_id text NOT NULL,
    token_hash text NOT NULL,
    issued_at  text NOT NULL,
    CONSTRAINT session_registration_tokens_pkey PRIMARY KEY (org_id, session_id),
    CONSTRAINT session_registration_tokens_token_hash_key UNIQUE (token_hash),
    CONSTRAINT session_registration_tokens_org_id_check CHECK (length(org_id) > 0)
);
