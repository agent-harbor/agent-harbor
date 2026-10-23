-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Remote LLM proxy authority (specs/Remote-LLM-Proxy-Trust.md § Device
-- authentication, § Certificate distribution; milestone M3 of
-- milestones/2026-10-16-Remote-LLM-Proxy.milestones.org, decisions Q1, Q3,
-- Q4, Q13). Every row belongs to one organization (`org_id`); the open
-- server's single user is organization zero.
--
-- llm_proxy_tokens: the bearer tokens of the remote proxy, both kinds in one
-- table so a value can never be valid as both.
-- * `kind` = 'device': a device proxy token (`ahpx_` prefix) issued to one
--   enrolled device (`device_id`, the 32-hex `ah_device_id::DeviceId`). The
--   proxy presents it to introspection.
-- * `kind` = 'service': a proxy service token (`ahps_` prefix) minted by an
--   operator for one proxy. It authenticates the proxy to the introspection
--   and registration endpoints and carries no device.
-- * `token_sha256` is the lowercase hex SHA-256 of the whole token. The token
--   is 256 random bits, so the unsalted hash cannot be inverted; the token
--   itself is returned once at issue and stored nowhere.
-- * `label`: an optional operator-facing name. `user_id`: the user the token
--   was issued by (NULL for the open server's anonymous owner).
-- * Times are Unix milliseconds. `expires_at` NULL = no expiry (service
--   tokens only; device tokens always expire). A token is revoked by setting
--   `revoked_at`; rows are kept so listing shows the history.
--
-- llm_proxy_revoked_devices: devices whose proxy access is revoked (Q13).
-- Revoking a device revokes its tokens and records the device here; while
-- the row exists the device cannot be issued a new token, and introspection
-- reports any of its tokens inactive. Allowing the device deletes the row.
--
-- llm_proxy_registrations: the fingerprint report (Q4). The proxy pushes the
-- certificate fingerprint and metadata of its CA (never the key) with its
-- service token; enrolled devices read it over their own authenticated
-- session. One proxy per organization. `not_after` / `rotated_at` are the
-- RFC 3339 strings the proxy reported, kept at full precision so a device
-- compares exactly what the proxy published; `name_constraints` is the JSON
-- name-constraint set of the CA.
CREATE TABLE llm_proxy_tokens (
    token_id TEXT PRIMARY KEY,
    org_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('device', 'service')),
    token_sha256 TEXT NOT NULL UNIQUE CHECK (length(token_sha256) = 64),
    device_id TEXT,
    label TEXT,
    user_id TEXT,
    created_at INTEGER NOT NULL,
    expires_at INTEGER,
    revoked_at INTEGER,
    revoked_reason TEXT,
    CHECK ((kind = 'device') = (device_id IS NOT NULL)),
    CHECK (kind = 'service' OR expires_at IS NOT NULL)
);

CREATE INDEX idx_llm_proxy_tokens_org_device ON llm_proxy_tokens (org_id, device_id);
CREATE INDEX idx_llm_proxy_tokens_org_kind ON llm_proxy_tokens (org_id, kind);

CREATE TABLE llm_proxy_revoked_devices (
    org_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    revoked_at INTEGER NOT NULL,
    revoked_by TEXT,
    reason TEXT,
    PRIMARY KEY (org_id, device_id)
);

CREATE TABLE llm_proxy_registrations (
    org_id TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    ca_sha256 TEXT NOT NULL CHECK (length(ca_sha256) = 64),
    not_after TEXT NOT NULL,
    rotated_at TEXT NOT NULL,
    name_constraints TEXT NOT NULL,
    service_token_id TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
