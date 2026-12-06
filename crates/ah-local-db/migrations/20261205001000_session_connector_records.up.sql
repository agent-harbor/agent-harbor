-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The record a session's launcher registers with the REST server that runs
-- the session's approved calls (platform
-- specs/Third-Party-Web-Integration.md § "Department SaaS connector hosts
-- through the out-of-uid broker", rules 5 and 9, decisions 21 and 22;
-- specs/Department-SaaS-Connectors.md § "The out-of-uid broker for connector
-- hosts (M8)", items 3 and 6; milestone M8 of the Department SaaS Connectors
-- plan, decisions D6 and D7).
--
-- One row per session, keyed by the session id: the session's trust class,
-- whether its launch carried the third-party grant marker, and its frozen
-- connector binding list (a JSON array of binding specs, each naming its
-- connector, vault service, credential, manifest hosts and kind). The server
-- plans every approved call of the session from this row, never from the
-- proposal or the request.
--
-- Insert-only: the record is frozen at launch, so a second registration for
-- the same session is refused by the primary key and nothing updates a row.
-- No foreign key to `sessions`: like a proposal, the record is read by
-- approved calls that may run after the session ended.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one new table. A build before this migration does not know it and
-- registers no record.

CREATE TABLE session_connector_records (
    session_id    TEXT PRIMARY KEY NOT NULL,
    org_id        TEXT NOT NULL,
    trust_class   TEXT NOT NULL
        CHECK (trust_class IN ('trusted-local', 'third-party-no-store')),
    third_party_grant INTEGER NOT NULL CHECK (third_party_grant IN (0, 1)),
    bindings      TEXT NOT NULL,
    registered_at TEXT NOT NULL
);
