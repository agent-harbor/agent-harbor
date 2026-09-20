-- OAuth 2.0 Device Authorization Grant (RFC 8628) backing store.
--
-- Supports the headless / SSH-safe `ah login` device flow specified in
-- specs/Public/Platform-Login-and-Credential-Sync.md (milestone M2). A device
-- with no usable browser requests a `device_code` + short `user_code`, the
-- human approves on a trusted device, and the device polls the token endpoint
-- until the standard JWT TokenPair is issued.
--
-- The high-entropy `device_code` is NEVER stored in the clear: only its
-- SHA-256 digest (`device_code_hash`, hex-encoded) is persisted and indexed,
-- mirroring how opaque bearer secrets are handled elsewhere. The low-entropy
-- `user_code` is stored as-is because it is only ever matched by an already
-- authenticated user on the approval endpoint.
--
-- `status` lifecycle: 'pending' -> 'approved' | 'denied' | 'expired',
-- and 'approved' -> 'consumed' once exchanged for a token pair (single use).

CREATE TABLE IF NOT EXISTS device_authorizations (
    id                TEXT PRIMARY KEY,
    -- Hex-encoded SHA-256 of the issued device_code; the raw code is never stored.
    device_code_hash  TEXT NOT NULL UNIQUE,
    -- Short, human-typable user code (e.g. "BCDF-GHJK").
    user_code         TEXT NOT NULL UNIQUE,
    -- pending | approved | denied | expired | consumed
    status            TEXT NOT NULL DEFAULT 'pending',
    -- Optional human-readable name of the requesting device (shown on approval UI).
    device_name       TEXT,
    created_at        TEXT NOT NULL,
    expires_at        TEXT NOT NULL,
    -- Last poll timestamp, used to enforce the RFC 8628 `slow_down` interval.
    last_polled_at    TEXT,
    -- The user who approved (NULL until approved); token pair is minted for them.
    approved_user_id  TEXT REFERENCES users(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_device_authorizations_user_code
    ON device_authorizations(user_code);
CREATE INDEX IF NOT EXISTS idx_device_authorizations_expires_at
    ON device_authorizations(expires_at);
