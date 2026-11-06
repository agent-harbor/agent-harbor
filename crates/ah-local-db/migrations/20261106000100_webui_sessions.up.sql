-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- WebUI sessions that outlive a server restart (specs/WebUI-PRD.md,
-- WSIGN-AREQ3 and WSIGN-AREQ4). One row per browser session minted by a
-- password sign-in, a passkey sign-in or a redeemed one-time link.
--
-- Only the hex SHA-256 digest of the session's 256-bit secret is kept: the
-- secret itself goes to the browser once, in an HttpOnly cookie, and nothing
-- here can be replayed as a cookie. No client address or user agent is kept.
-- Times are Unix seconds. `expires_at` slides forward on use; the server
-- writes it at most once a minute per session. `revoked_at` is set by a
-- sign-out or a password change; revoked and expired rows are deleted by the
-- server's hourly prune. The table carries no tenant column: it belongs to
-- the single-user server whose owner every session signs in as.
CREATE TABLE webui_sessions (
    secret_digest TEXT PRIMARY KEY,
    method TEXT NOT NULL CHECK (method IN ('password', 'passkey', 'login-link')),
    keep_signed_in INTEGER NOT NULL CHECK (keep_signed_in IN (0, 1)),
    created_at INTEGER NOT NULL,
    last_used_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    revoked_at INTEGER
);

CREATE INDEX idx_webui_sessions_expires_at ON webui_sessions (expires_at);
