-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The passkeys a person of an organization registered to confirm, on a hosted
-- (multi-tenant) deployment, that it is them deciding an approval request,
-- driving its surface or granting the payment capability
-- (specs/Interactive-Login-Requests.md APR-AREQ6, the hosted passkey of
-- 2026-11-17; milestone AQ10 of
-- milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org).
--
-- One row per WebAuthn credential (https://www.w3.org/TR/webauthn-3/), keyed by
-- the organization and the credential id. Only public material is kept: the
-- credential id (base64url), the ES256 public key as an uncompressed SEC1
-- point (base64url) and the signature counter of the last accepted assertion.
--
-- * `user_id`: the person (the authenticated principal) the passkey belongs
--   to; an assertion confirms only that person.
-- * `sign_count`: raised by every accepted assertion; an assertion whose
--   counter does not increase disables the passkey (a cloned authenticator).
-- * `disabled_at`: set when the passkey was disabled; a disabled passkey
--   never confirms anyone.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one new table. A build before this migration does not know it.

CREATE TABLE person_passkeys (
    org_id        TEXT NOT NULL,
    credential_id TEXT NOT NULL CHECK (length(credential_id) > 0),
    user_id       TEXT NOT NULL CHECK (length(user_id) > 0),
    public_key    TEXT NOT NULL CHECK (length(public_key) > 0),
    sign_count    INTEGER NOT NULL CHECK (sign_count >= 0),
    nickname      TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    last_used_at  TEXT,
    disabled_at   TEXT,
    PRIMARY KEY (org_id, credential_id)
);

CREATE INDEX idx_person_passkeys_person ON person_passkeys (org_id, user_id);
