-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Interactive-Login-Requests.md APR-AREQ6, the hosted
-- passkey).
--
-- Hosted posture (Hosted-Tenant-Isolation.md, class R): every row belongs to
-- one organization. `ah-migrate` converges the relation to the forced tenant
-- floor on `org_id` with request SELECT, INSERT and UPDATE: the person-passkey
-- routes register a passkey (INSERT), read a person's passkeys (SELECT) and
-- record an assertion's counter or disable a passkey (UPDATE), each in the
-- organization's signed tenant transaction. Nothing deletes a passkey (a
-- disabled one stays on record), so the request role gets no DELETE. The text
-- key has no sequence.

CREATE TABLE person_passkeys (
    org_id        text NOT NULL,
    credential_id text NOT NULL,
    user_id       text NOT NULL,
    public_key    text NOT NULL,
    sign_count    bigint NOT NULL,
    nickname      text NOT NULL,
    created_at    text NOT NULL,
    last_used_at  text,
    disabled_at   text,
    CONSTRAINT person_passkeys_pkey PRIMARY KEY (org_id, credential_id),
    CONSTRAINT person_passkeys_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT person_passkeys_credential_id_check CHECK (length(credential_id) > 0),
    CONSTRAINT person_passkeys_user_id_check CHECK (length(user_id) > 0),
    CONSTRAINT person_passkeys_public_key_check CHECK (length(public_key) > 0),
    CONSTRAINT person_passkeys_sign_count_check CHECK (sign_count >= 0)
);

CREATE INDEX idx_person_passkeys_person ON person_passkeys USING btree (org_id, user_id);
