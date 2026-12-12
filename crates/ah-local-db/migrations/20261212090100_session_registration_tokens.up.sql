-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The launcher's registration channel for the session connector record
-- (platform specs/Third-Party-Web-Integration.md § "Department SaaS connector
-- hosts through the out-of-uid broker", rule 5 and decision 21; milestone M8
-- of the Department SaaS Connectors plan, slice E2b).
--
-- 1. `session_connector_records` is keyed by organization and session, not
--    by session alone. Every read of a record is scoped to the session's
--    organization; under a key of `session_id` alone, another organization
--    that registered the same session id first would have left the owning
--    organization with no record, which a trusted-local server reads as a
--    trusted session. Each organization's record is now its own row, and a
--    second registration in the same organization is still refused by the
--    key. SQLite cannot change a primary key in place, so the table is
--    rebuilt with its rows.
--
-- 2. `session_registration_tokens` holds each session's single-use
--    registration token, which the server that places the session mints and
--    hands to its launcher over the launch secrets. Only the token's SHA-256
--    is kept, with the organization and the session it was minted for; the
--    registration that presents it deletes the row in the same transaction
--    that writes the record, so a token registers once and is then gone. One
--    outstanding token per session: minting another replaces it.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): the records keep every column, and a build before this migration
-- writes no record (no route registers one) and does not know the new table.

CREATE TABLE session_connector_records_by_org (
    session_id    TEXT NOT NULL,
    org_id        TEXT NOT NULL,
    trust_class   TEXT NOT NULL
        CHECK (trust_class IN ('trusted-local', 'third-party-no-store')),
    third_party_grant INTEGER NOT NULL CHECK (third_party_grant IN (0, 1)),
    bindings      TEXT NOT NULL,
    registered_at TEXT NOT NULL,
    PRIMARY KEY (org_id, session_id)
);

INSERT INTO session_connector_records_by_org
    (session_id, org_id, trust_class, third_party_grant, bindings, registered_at)
SELECT session_id, org_id, trust_class, third_party_grant, bindings, registered_at
FROM session_connector_records;

DROP TABLE session_connector_records;

ALTER TABLE session_connector_records_by_org RENAME TO session_connector_records;

CREATE TABLE session_registration_tokens (
    org_id     TEXT NOT NULL,
    session_id TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    issued_at  TEXT NOT NULL,
    PRIMARY KEY (org_id, session_id)
);
