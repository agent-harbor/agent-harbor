-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Session-Sharing M6: persisted `share_grant` records behind session
-- permalinks (Session-Sharing.md §"Permalink and Token Model" / §"Access
-- Control"). Each row is a per-session capability grant: a `mode`
-- (view|suggest|drive) and audience `scope` (anyone_with_link|signed_in|
-- org_members), bound to a session and its owning tenant, addressed by an
-- opaque, revocable `token`.
--
-- The token is NOT a secret embedded in the session — it is a random handle to
-- this record. Revoking a link sets `revoked_at`, invalidating the token
-- without touching the session or any other grant. Expiry (`expires_at`) is an
-- independent caveat. `max_drivers` caps drive-link concurrency; `approval_policy`
-- routes suggest-grant proposals (both consumed by M8/M9).
--
-- Dialect note: SQLite dialect, run verbatim by `sqlx::migrate!` against the
-- local single-node store; a PostgreSQL-flavoured copy is kept in
-- `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS share_grants (
    -- Unique grant id (UUID/ULID).
    id               TEXT NOT NULL PRIMARY KEY,
    -- The session this grant authorizes reaching.
    session_id       TEXT NOT NULL,
    -- The owning tenant (multi-tenant isolation for list/revoke; token
    -- resolution is a capability and crosses tenants by design).
    tenant_id        TEXT NOT NULL,
    -- The owner who minted the share (ah_user_id), when known. NULL in
    -- single-user OSS mode.
    created_by       TEXT,
    -- Capability mode tag: 'view' | 'suggest' | 'drive'.
    mode             TEXT NOT NULL,
    -- Audience scope tag: 'anyone_with_link' | 'signed_in' | 'org_members'.
    scope            TEXT NOT NULL,
    -- Opaque capability token carried in the permalink `st=<token>` query.
    token            TEXT NOT NULL,
    -- Expiry, unix epoch seconds. NULL = no expiry.
    expires_at       INTEGER,
    -- Revocation time, unix epoch seconds. NON-NULL = revoked (token invalid).
    revoked_at       INTEGER,
    -- Concurrency cap for drive links. NULL = unbounded.
    max_drivers      INTEGER,
    -- Approval routing policy for suggest grants:
    -- 'always_human' | 'auto_within_boundary' | 'auto_after_delay'. NULL = none.
    approval_policy  TEXT,
    -- Creation time, unix epoch seconds.
    created_at       INTEGER NOT NULL,
    -- One row per opaque token.
    UNIQUE (token)
);

CREATE INDEX IF NOT EXISTS idx_share_grants_session ON share_grants(session_id);
CREATE INDEX IF NOT EXISTS idx_share_grants_tenant ON share_grants(tenant_id);
CREATE INDEX IF NOT EXISTS idx_share_grants_token ON share_grants(token);
