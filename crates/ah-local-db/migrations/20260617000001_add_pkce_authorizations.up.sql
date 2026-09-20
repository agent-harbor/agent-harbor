-- OAuth 2.0 Authorization Code + PKCE (RFC 7636) backing store.
--
-- Supports the `ah login --browser` loopback-redirect login path specified in
-- specs/Public/Platform-Login-and-Credential-Sync.md (milestone M13). A machine
-- with a usable browser starts an Authorization-Code + PKCE flow:
--
--   1. GET  /api/v1/auth/authorize?response_type=code&client_id=..&redirect_uri=
--           ..&state=..&code_challenge=..&code_challenge_method=S256
--      The platform authenticates the user (reusing the existing session/auth)
--      and issues a short-lived authorization `code` bound to the PKCE
--      `code_challenge`, the loopback `redirect_uri`, and the opaque `state`.
--   2. POST /api/v1/auth/token  (grant_type=authorization_code)
--      The client exchanges `code` + `code_verifier` + `redirect_uri` for the
--      standard JWT TokenPair. The platform validates the PKCE S256 binding
--      (BASE64URL(SHA256(verifier)) == code_challenge), the redirect match, and
--      single-use / expiry before issuing tokens.
--
-- The high-entropy authorization `code` is NEVER stored in the clear: only its
-- hex-encoded SHA-256 digest (`code_hash`) is persisted and indexed, mirroring
-- how the `device_authorizations` table treats the opaque `device_code`. The
-- `code_challenge` is a public PKCE value (it is sent in the clear on the
-- authorize request by design) so it is stored as-is for the exchange check.
--
-- `status` lifecycle: 'issued' -> 'consumed' once exchanged for a token pair
-- (single use); an expired or wrong-verifier exchange leaves it 'issued' but
-- the row is rejected by the handler.

CREATE TABLE IF NOT EXISTS pkce_authorizations (
    id                     TEXT PRIMARY KEY,
    -- Hex-encoded SHA-256 of the issued authorization code; raw code never stored.
    code_hash              TEXT NOT NULL UNIQUE,
    -- PKCE code challenge (BASE64URL(SHA256(verifier))) — a public value.
    code_challenge         TEXT NOT NULL,
    -- PKCE challenge method; only 'S256' is accepted.
    code_challenge_method  TEXT NOT NULL DEFAULT 'S256',
    -- Loopback redirect URI the code is bound to; must match on exchange.
    redirect_uri           TEXT NOT NULL,
    -- Opaque OAuth client identifier supplied on the authorize request.
    client_id              TEXT,
    -- Opaque CSRF `state` echoed back to the client on the redirect.
    state                  TEXT,
    -- issued | consumed
    status                 TEXT NOT NULL DEFAULT 'issued',
    created_at             TEXT NOT NULL,
    expires_at             TEXT NOT NULL,
    -- The authenticated user the code (and resulting token pair) is minted for.
    user_id                TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_pkce_authorizations_expires_at
    ON pkce_authorizations(expires_at);
