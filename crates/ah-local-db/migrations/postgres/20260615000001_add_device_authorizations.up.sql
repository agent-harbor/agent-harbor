-- OAuth 2.0 Device Authorization Grant (RFC 8628) backing store (PostgreSQL).
--
-- PostgreSQL equivalent of the SQLite `device_authorizations` migration. See
-- specs/Public/Platform-Login-and-Credential-Sync.md (milestone M2) and the
-- SQLite up-migration for the full rationale.
--
-- Timestamp columns are TEXT (RFC 3339 / ISO-8601) rather than TIMESTAMPTZ so
-- the platform handlers — which run over the sqlx `Any` driver and bind
-- string timestamps identically for SQLite and PostgreSQL — behave the same on
-- both backends. The device_code is stored only as its hex-encoded SHA-256
-- digest; the raw value is never persisted.
--
-- `approved_user_id` is intentionally NOT a foreign key here: the `users`
-- table is provisioned by the platform-side schema (it is not part of this
-- PostgreSQL migration set), so we avoid a dangling reference. Referential
-- integrity for the approving user is enforced at the application layer.

CREATE TABLE IF NOT EXISTS device_authorizations (
    id                TEXT PRIMARY KEY,
    device_code_hash  TEXT NOT NULL UNIQUE,
    user_code         TEXT NOT NULL UNIQUE,
    status            TEXT NOT NULL DEFAULT 'pending',
    device_name       TEXT,
    created_at        TEXT NOT NULL,
    expires_at        TEXT NOT NULL,
    last_polled_at    TEXT,
    approved_user_id  TEXT
);

CREATE INDEX IF NOT EXISTS idx_device_authorizations_user_code
    ON device_authorizations(user_code);
CREATE INDEX IF NOT EXISTS idx_device_authorizations_expires_at
    ON device_authorizations(expires_at);
