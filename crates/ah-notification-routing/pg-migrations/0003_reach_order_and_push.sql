-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Notification Routing A.10: the tables behind reaching the user where they
-- are (specs/Notification-Routing.md § Database Schema, § Whereabouts,
-- § Presence-Aware Resolution, § Per-Sink Configuration Reference → Push).
--
-- The PostgreSQL counterpart of migrations/0005_reach_order_and_push.sql, for
-- the single-owner PostgreSQL mode (same columns, same meaning).
--
-- * push_subscriptions — the Web Push subscriptions (RFC 8030) a user's
--   devices registered. `p256dh` and `auth_secret` are the browser's public
--   key and shared authentication secret for encrypting to it (RFC 8291);
--   they are not Agent Harbor credentials. The VAPID private key is a server
--   credential and is never stored here.
-- * notification_escalations — where a response-required notification's
--   reach-order walk and failover chain stand, so a restart resumes at the
--   target and deadline it had reached.
-- * notification_preferences — a user's reach order.
--
-- THIS FILE IS IMMUTABLE once landed. Schema changes are appended as new
-- numbered files; the PostgreSQL runner applies it once, by version.

CREATE TABLE IF NOT EXISTS push_subscriptions (
    id                  TEXT PRIMARY KEY,
    org_id              TEXT NOT NULL,
    user_id             TEXT NOT NULL,
    device_id           TEXT NOT NULL,
    device_label        TEXT,
    platform            TEXT NOT NULL,
    provider            TEXT NOT NULL,
    endpoint            TEXT NOT NULL,
    p256dh              TEXT NOT NULL,
    auth_secret         TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    last_success_at     TEXT,
    last_failure        TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS push_subscriptions_endpoint
    ON push_subscriptions (org_id, endpoint);
CREATE INDEX IF NOT EXISTS push_subscriptions_user
    ON push_subscriptions (org_id, user_id);

CREATE TABLE IF NOT EXISTS notification_escalations (
    notification_id     TEXT PRIMARY KEY REFERENCES notifications(id),
    org_id              TEXT NOT NULL,
    route_id            TEXT,
    -- Position in the reach order (0-based); past its end, the failover chain.
    target_index        INTEGER NOT NULL,
    -- RFC 3339: when the current target's timeout runs out.
    deadline            TEXT NOT NULL,
    -- Failover hops taken (bounded by FailoverChain::max_escalations).
    escalations         INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS notification_escalations_deadline
    ON notification_escalations (deadline);

CREATE TABLE IF NOT EXISTS notification_preferences (
    org_id              TEXT NOT NULL,
    user_id             TEXT NOT NULL,
    -- JSON reach order (§ Presence-Aware Resolution).
    reach_order         bytea NOT NULL,
    updated_at          TEXT NOT NULL,
    PRIMARY KEY (org_id, user_id)
);
