-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- M27 API key storage (PostgreSQL twin). See the SQLite sibling in
-- `migrations/` for the full rationale and security model: only the Argon2id
-- PHC hash is persisted, `key_prefix` is a display-only fragment, and
-- revocation is a soft delete (`revoked_at`) so the dashboard keeps listing the
-- key with a "Revoked" badge.
--
-- Type mapping vs the SQLite source (matching the OT1/OT5 twins): `orgs.id` is
-- UUID, so the `org_id` FK is UUID; timestamps stay TEXT (ISO-8601) because the
-- handlers format them in Rust and compare them as strings.

CREATE TABLE IF NOT EXISTS api_keys (
    id           TEXT PRIMARY KEY,
    org_id       UUID NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    description  TEXT,
    key_prefix   TEXT NOT NULL,
    key_hash     TEXT NOT NULL,
    created_at   TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z',
    expires_at   TEXT,
    last_used_at TEXT,
    revoked_at   TEXT
);

CREATE INDEX IF NOT EXISTS idx_api_keys_org_created ON api_keys(org_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_api_keys_prefix ON api_keys(key_prefix);
CREATE INDEX IF NOT EXISTS idx_api_keys_org_live ON api_keys(org_id) WHERE revoked_at IS NULL;
