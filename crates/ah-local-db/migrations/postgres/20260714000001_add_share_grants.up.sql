-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Session-Sharing M6: persisted `share_grant` records behind session
-- permalinks. PostgreSQL-flavoured copy of the SQLite migration; see the
-- `migrations/` sibling and Session-Sharing.md §"Permalink and Token Model".

CREATE TABLE IF NOT EXISTS share_grants (
    id               TEXT NOT NULL PRIMARY KEY,
    session_id       TEXT NOT NULL,
    tenant_id        TEXT NOT NULL,
    created_by       TEXT,
    mode             TEXT NOT NULL,
    scope            TEXT NOT NULL,
    token            TEXT NOT NULL,
    expires_at       BIGINT,
    revoked_at       BIGINT,
    max_drivers      BIGINT,
    approval_policy  TEXT,
    created_at       BIGINT NOT NULL,
    UNIQUE (token)
);

CREATE INDEX IF NOT EXISTS idx_share_grants_session ON share_grants(session_id);
CREATE INDEX IF NOT EXISTS idx_share_grants_tenant ON share_grants(tenant_id);
CREATE INDEX IF NOT EXISTS idx_share_grants_token ON share_grants(token);
