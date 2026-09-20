-- OAuth 2.0 Authorization Code + PKCE (RFC 7636) backing store (PostgreSQL).
--
-- PostgreSQL equivalent of the SQLite `pkce_authorizations` migration. See
-- specs/Public/Platform-Login-and-Credential-Sync.md (milestone M13) and the
-- SQLite up-migration for the full rationale.
--
-- Timestamp columns are TEXT (RFC 3339 / ISO-8601) rather than TIMESTAMPTZ so
-- the platform handlers — which run over the sqlx `Any` driver and bind string
-- timestamps identically for SQLite and PostgreSQL — behave the same on both
-- backends. The authorization code is stored only as its hex-encoded SHA-256
-- digest; the raw value is never persisted.
--
-- `user_id` is intentionally NOT a foreign key here: the `users` table is
-- provisioned by the platform-side schema (it is not part of this PostgreSQL
-- migration set), so we avoid a dangling reference and enforce referential
-- integrity at the application layer, exactly as the `device_authorizations`
-- and `vault_objects` PostgreSQL migrations do.

CREATE TABLE IF NOT EXISTS pkce_authorizations (
    id                     TEXT PRIMARY KEY,
    code_hash              TEXT NOT NULL UNIQUE,
    code_challenge         TEXT NOT NULL,
    code_challenge_method  TEXT NOT NULL DEFAULT 'S256',
    redirect_uri           TEXT NOT NULL,
    client_id              TEXT,
    state                  TEXT,
    status                 TEXT NOT NULL DEFAULT 'issued',
    created_at             TEXT NOT NULL,
    expires_at             TEXT NOT NULL,
    user_id                TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_pkce_authorizations_expires_at
    ON pkce_authorizations(expires_at);
