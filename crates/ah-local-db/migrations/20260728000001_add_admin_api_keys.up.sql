-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- M27 (Admin Dashboard Backend API): durable storage for per-org API keys.
-- See specs/Public/Multi-Tenant-Access-Point.plan.org (M27 → Implementation
-- Details → `/admin/tenants/{id}/api-keys`).
--
-- Before this migration `ah-admin-api` stuffed key metadata into the generic
-- `kv` table under scope 'api_keys' as an explicit stop-gap. That gave no
-- indexing, no referential integrity to `orgs`, and no way to list keys, so
-- `GET /admin/tenants/{id}/api-keys` returned a hardcoded empty list.
--
-- Security model:
--   * `key_hash` holds the Argon2id PHC string (salt + params + digest) of the
--     one-time plaintext key. The plaintext is returned exactly once from the
--     create endpoint and is NEVER persisted anywhere.
--   * `key_prefix` is a display-only, non-secret fragment ("ah_" + the first 8
--     hex chars, then an ellipsis) so operators can identify a key in the list
--     without the secret. 8 hex chars of a 256-bit key is not enough material
--     to mount an offline search, and it is what the dashboard renders.
--
-- Lifecycle columns:
--   * `revoked_at` NULL ⇒ the key is live. Revocation is a soft-delete: the row
--     is preserved for audit, and the dashboard keeps listing it with a
--     "Revoked" badge and no revoke action. This is why revocation sets a
--     timestamp instead of deleting the row.
--   * `expires_at` NULL ⇒ never expires. Expiry is rendered by the dashboard
--     from this column; it is deliberately NOT folded into revocation so the
--     two states stay distinguishable.
--   * `last_used_at` is written by whichever service authenticates with the key.

PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS api_keys (
    id           TEXT PRIMARY KEY,                                   -- UUID
    -- Owning org. Org is the isolation boundary for every admin query.
    org_id       TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    -- Operator-supplied label ("Production API", …). Optional.
    description  TEXT,
    -- Display-only prefix, e.g. "ah_a1b2c3d4...". Never the whole key.
    key_prefix   TEXT NOT NULL,
    -- Argon2id PHC string of the plaintext key. Never the plaintext itself.
    key_hash     TEXT NOT NULL,
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    -- NULL ⇒ never expires.
    expires_at   TEXT,
    -- NULL ⇒ never used.
    last_used_at TEXT,
    -- NULL ⇒ live. Non-NULL ⇒ revoked at this instant (soft delete).
    revoked_at   TEXT
);

-- The list endpoint is always "keys of one org, newest first".
CREATE INDEX IF NOT EXISTS idx_api_keys_org_created ON api_keys(org_id, created_at DESC);
-- Prefix lookup for the authentication path (narrow the Argon2 verify set).
CREATE INDEX IF NOT EXISTS idx_api_keys_prefix ON api_keys(key_prefix);
-- Live keys of an org: the hot path for authentication and quota checks.
CREATE INDEX IF NOT EXISTS idx_api_keys_org_live ON api_keys(org_id) WHERE revoked_at IS NULL;
