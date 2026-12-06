-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The front-ends an organization's person enrolled to decide approval requests
-- themselves (specs/Interactive-Login-Requests.md APR-AREQ12, proposed
-- 2026-12-02): each holds a decision key in its platform's key store (a Secure
-- Enclave, Windows Hello or TPM key) that the platform uses only after
-- confirming the person, and the server keeps its public half.
--
-- One row per front-end name in an organization. Only public material is kept:
-- the P-256 public key as an uncompressed SEC1 point (base64url).
--
-- * `enrolled_by`: the person who enrolled it (with the APR-AREQ6 confirmation);
--   its decisions are that person's.
-- * `revoked_at`: set when it was revoked; a revoked front-end's decisions are
--   refused, and its name is not enrolled again.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one new table. A build before this migration does not know it.

CREATE TABLE approval_front_ends (
    org_id       TEXT NOT NULL,
    name         TEXT NOT NULL CHECK (length(name) > 0),
    public_key   TEXT NOT NULL CHECK (length(public_key) > 0),
    enrolled_by  TEXT NOT NULL CHECK (length(enrolled_by) > 0),
    enrolled_at  TEXT NOT NULL,
    last_used_at TEXT,
    revoked_at   TEXT,
    PRIMARY KEY (org_id, name)
);
