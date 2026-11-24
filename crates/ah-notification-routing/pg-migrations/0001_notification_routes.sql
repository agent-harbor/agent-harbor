-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The routing store of the single-owner PostgreSQL mode: the PostgreSQL
-- counterpart of the `notification_routes` table in
-- `migrations/0001_notifications.sql` (the SQLite store), same columns, same
-- meaning, same two indexes (specs/Notification-Routing.md § "Database Schema";
-- specs/One-Click-Cloud-Launchers.md § Database Profile Selection, "Single-owner
-- PostgreSQL mode").
--
-- Only the routing configuration lives here; the inbox tables are the next
-- migration (`0002_notification_inbox.sql`). The agent-notification queue
-- stays in the per-host SQLite file by design.
--
-- Differences from SQLite are the PostgreSQL spellings of the same storage:
-- `bytea` for the JSON-bytes blob columns (see store.rs for why the blobs are
-- JSON rather than postcard), `bigint` for `priority` and `boolean` for
-- `enabled`. `created_at` / `updated_at` stay RFC 3339 text exactly as SQLite
-- stores them, so both backends order and decode them identically.
--
-- This table is created by the notification-routing crate's own runner
-- (`store::NotificationStore::with_postgres_routes_at_url`), never by the
-- hosted migration set: the hosted multi-tenant schema is unchanged and carries
-- no such table. There is no row-level security: single-owner mode has one
-- owner principal and no org context.
--
-- THIS FILE IS IMMUTABLE. Schema changes are appended as new numbered files.

CREATE TABLE IF NOT EXISTS notification_routes (
    id            text PRIMARY KEY,               -- UUIDv7
    org_id        text NOT NULL,
    owner_scope   text NOT NULL,                  -- delegated_agent|user|tenant|builtin
    owner_id      text NOT NULL,
    name          text,
    match_filter  bytea NOT NULL,                 -- JSON-serialized MatchFilter
    sink_kind     text NOT NULL,
    sink_config   bytea NOT NULL,
    priority      bigint NOT NULL DEFAULT 0,
    fanout        text NOT NULL,
    failover      bytea,
    enabled       boolean NOT NULL DEFAULT true,
    created_at    text NOT NULL,
    updated_at    text NOT NULL
);

CREATE INDEX IF NOT EXISTS notification_routes_owner
    ON notification_routes (owner_scope, owner_id, enabled);
CREATE INDEX IF NOT EXISTS notification_routes_tenant
    ON notification_routes (org_id, owner_scope, enabled);
