-- Milestone A.1 of the Notification-Routing initiative.
--
-- See specs/Public/Notification-Routing.md §"Database Schema" for the
-- authoritative shape.  Three tables land together:
--
--   notifications          — one row per notification flowing through the
--                            router.  Created when a source publishes;
--                            outlives delivery and inbox acknowledgement
--                            so the WebUI inbox can list historical
--                            notifications.
--
--   notification_deliveries — one row per (notification, sink) pair.  A
--                            single notification fanned out to two sinks
--                            yields two delivery rows.  Tracks per-sink
--                            state machine, attempts, last_error, and
--                            the typed response payload.
--
--   notification_routes    — configuration rows owned by a delegated
--                            agent, user, tenant, or the built-in
--                            default set.  Drives sink selection at
--                            publish time.
--
-- The `payload`, `response_schema`, `match_filter`, `sink_config`, and
-- `failover` columns hold UTF-8 JSON bytes.  (The original spec text
-- called for postcard for compactness, but postcard can't encode the
-- adjacently-tagged enums or `serde_json::Value` fields these types
-- use; see crates/ah-notification-routing/src/store.rs for the
-- rationale.)
--
-- A.1 only persists routes (no notifications are produced yet — that
-- lands in A.2 along with the WebUiInboxSink).  The two delivery tables
-- ship now so the CRUD path can reference them without a follow-up
-- migration.

CREATE TABLE IF NOT EXISTS notifications (
    id                  TEXT PRIMARY KEY,            -- UUIDv7
    tenant_id           TEXT NOT NULL,
    recipient_kind      TEXT NOT NULL,               -- user|role|service
    recipient_id        TEXT NOT NULL,
    kind                TEXT NOT NULL,
    urgency             TEXT NOT NULL,
    source_kind         TEXT NOT NULL,
    source_ref          TEXT,                        -- e.g. session_id
    payload             BLOB NOT NULL,               -- JSON-serialized NotificationPayload (was postcard in spec; see store.rs)
    expect_response     INTEGER NOT NULL,            -- 0|1
    response_schema     BLOB,
    state               TEXT NOT NULL,               -- see NotificationState
    correlation_id      TEXT,
    idempotency_key     TEXT,
    created_at          TEXT NOT NULL,
    expires_at          TEXT,
    completed_at        TEXT
);

CREATE INDEX IF NOT EXISTS notifications_recipient
    ON notifications (tenant_id, recipient_kind, recipient_id, state);
CREATE INDEX IF NOT EXISTS notifications_source
    ON notifications (source_kind, source_ref);
CREATE UNIQUE INDEX IF NOT EXISTS notifications_idempotency
    ON notifications (tenant_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

CREATE TABLE IF NOT EXISTS notification_deliveries (
    id                  TEXT PRIMARY KEY,            -- UUIDv7
    notification_id     TEXT NOT NULL REFERENCES notifications(id),
    sink_id             TEXT NOT NULL,
    state               TEXT NOT NULL,
    attempts            INTEGER NOT NULL DEFAULT 0,
    last_attempt_at     TEXT,
    last_error          TEXT,
    external_ref        TEXT,
    delivered_at        TEXT,
    responded_at        TEXT,
    response_payload    BLOB
);

CREATE INDEX IF NOT EXISTS notification_deliveries_notif
    ON notification_deliveries (notification_id);
CREATE INDEX IF NOT EXISTS notification_deliveries_state
    ON notification_deliveries (state);

CREATE TABLE IF NOT EXISTS notification_routes (
    id                  TEXT PRIMARY KEY,            -- UUIDv7
    tenant_id           TEXT NOT NULL,               -- always populated; required for tenant-scoped CRUD
    owner_scope         TEXT NOT NULL,               -- delegated_agent|user|tenant|builtin
    owner_id            TEXT NOT NULL,
    name                TEXT,
    match_filter        BLOB NOT NULL,               -- JSON-serialized MatchFilter (was postcard in spec; see store.rs)
    sink_kind           TEXT NOT NULL,
    sink_config         BLOB NOT NULL,
    priority            INTEGER NOT NULL DEFAULT 0,
    fanout              TEXT NOT NULL,
    failover            BLOB,
    enabled             INTEGER NOT NULL DEFAULT 1,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS notification_routes_owner
    ON notification_routes (owner_scope, owner_id, enabled);
CREATE INDEX IF NOT EXISTS notification_routes_tenant
    ON notification_routes (tenant_id, owner_scope, enabled);
