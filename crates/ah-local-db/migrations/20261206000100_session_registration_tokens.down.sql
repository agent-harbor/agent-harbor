-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261206000100_session_registration_tokens: drops the tokens and
-- keys the records by session alone again. Fails if two organizations hold a
-- record for the same session id, which the earlier key cannot represent.

DROP TABLE IF EXISTS session_registration_tokens;

CREATE TABLE session_connector_records_by_session (
    session_id    TEXT PRIMARY KEY NOT NULL,
    org_id        TEXT NOT NULL,
    trust_class   TEXT NOT NULL
        CHECK (trust_class IN ('trusted-local', 'third-party-no-store')),
    third_party_grant INTEGER NOT NULL CHECK (third_party_grant IN (0, 1)),
    bindings      TEXT NOT NULL,
    registered_at TEXT NOT NULL
);

INSERT INTO session_connector_records_by_session
    (session_id, org_id, trust_class, third_party_grant, bindings, registered_at)
SELECT session_id, org_id, trust_class, third_party_grant, bindings, registered_at
FROM session_connector_records;

DROP TABLE session_connector_records;

ALTER TABLE session_connector_records_by_session RENAME TO session_connector_records;
