-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The inbox of the single-owner PostgreSQL mode: the PostgreSQL counterpart of
-- the `notifications` and `notification_deliveries` tables of the SQLite store
-- (`migrations/0001_notifications.sql` plus the `trust` column of
-- `migrations/0002_agent_notification_channel.sql`), same columns, same meaning,
-- same indexes (specs/Notification-Routing.md § "Database Schema" and
-- "Storage by deployment profile"; specs/One-Click-Cloud-Launchers.md
-- § "Single-owner PostgreSQL mode").
--
-- The inbox is hub state: in this mode it lives next to `notification_routes`
-- in the hub's PostgreSQL and the per-host SQLite file's copies of these tables
-- are never read or written. The agent-notification queue (`agent_session_events`
-- and its reader cursors) is per-machine state and is not part of this schema.
--
-- PostgreSQL spellings of the same storage as in 0001: `bytea` for the JSON-bytes
-- blob columns, `bigint` for counters, `boolean` for `expect_response`; the
-- timestamps stay RFC 3339 text exactly as SQLite stores them, so both backends
-- order and decode them identically.
--
-- No row-level security: single-owner mode has one owner principal and no org
-- context; every query still carries the mandatory `org_id` predicate.
--
-- THIS FILE IS IMMUTABLE. Schema changes are appended as new numbered files.

CREATE TABLE IF NOT EXISTS notifications (
    id                  text PRIMARY KEY,            -- UUIDv7
    org_id              text NOT NULL,
    recipient_kind      text NOT NULL,               -- user|role|service
    recipient_id        text NOT NULL,
    kind                text NOT NULL,
    urgency             text NOT NULL,
    source_kind         text NOT NULL,
    source_ref          text,                        -- e.g. session_id
    payload             bytea NOT NULL,              -- JSON-serialized NotificationPayload
    expect_response     boolean NOT NULL,
    response_schema     bytea,
    state               text NOT NULL,               -- see NotificationState
    correlation_id      text,
    idempotency_key     text,
    created_at          text NOT NULL,
    expires_at          text,
    completed_at        text,
    trust               text NOT NULL DEFAULT 'external'
);

CREATE INDEX IF NOT EXISTS notifications_recipient
    ON notifications (org_id, recipient_kind, recipient_id, state);
CREATE INDEX IF NOT EXISTS notifications_source
    ON notifications (source_kind, source_ref);
CREATE UNIQUE INDEX IF NOT EXISTS notifications_idempotency
    ON notifications (org_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

CREATE TABLE IF NOT EXISTS notification_deliveries (
    id                  text PRIMARY KEY,            -- UUIDv7
    notification_id     text NOT NULL REFERENCES notifications(id),
    sink_id             text NOT NULL,
    state               text NOT NULL,
    attempts            bigint NOT NULL DEFAULT 0,
    last_attempt_at     text,
    last_error          text,
    external_ref        text,
    delivered_at        text,
    responded_at        text,
    response_payload    bytea
);

CREATE INDEX IF NOT EXISTS notification_deliveries_notif
    ON notification_deliveries (notification_id);
CREATE INDEX IF NOT EXISTS notification_deliveries_state
    ON notification_deliveries (state);
