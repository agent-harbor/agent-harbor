-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Notification Routing: the source tokens a process outside every Agent
-- Harbor session publishes with (specs/Notification-Routing.md § Publish from
-- outside the substrate). They live in the routing store, beside
-- notification_routes.
--
-- * notification_source_tokens — one operator-issued bearer token: issued in
--   one organization (`org_id`), named (`name`, unique in the organization),
--   and scoped to the kinds it may publish (`kinds`, a JSON array of
--   NotificationKind spellings) and the recipient references it may address
--   (`recipients`, a JSON array of references such as
--   `responsibility:main-manager`). The secret is shown once, when the token
--   is created; only its SHA-256 (`token_hash`, lowercase hex) is stored.
--
-- The PostgreSQL counterpart of migrations/0006_notification_source_tokens.sql,
-- for the single-owner PostgreSQL mode (same columns, same meaning).
--
-- THIS FILE IS IMMUTABLE once landed. Schema changes are appended as new
-- numbered files; the PostgreSQL runner applies it once, by version.

CREATE TABLE IF NOT EXISTS notification_source_tokens (
    id                  TEXT PRIMARY KEY,
    org_id              TEXT NOT NULL,
    name                TEXT NOT NULL,
    token_hash          TEXT NOT NULL,
    kinds               TEXT NOT NULL,
    recipients          TEXT NOT NULL,
    created_at          TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS notification_source_tokens_name
    ON notification_source_tokens (org_id, name);
CREATE UNIQUE INDEX IF NOT EXISTS notification_source_tokens_hash
    ON notification_source_tokens (org_id, token_hash);
