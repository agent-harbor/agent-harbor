-- GitHub-Channel M1: dedup-on-delivery for inbound webhooks.
--
-- GitHub may retry deliveries that don't respond with 2xx in the SLA
-- window.  The X-GitHub-Delivery header is the canonical idempotency
-- key.  The handler does INSERT OR IGNORE; on a duplicate (rows_affected
-- == 0) it returns 200 immediately without dispatching the event a
-- second time.
--
-- Forward-compatible: GitLab uses X-Gitlab-Event-UUID, JIRA uses the
-- "atl-request-id" header, Plane uses X-Plane-Delivery, etc.  Each
-- adapter's ConversationalChannel::extract_delivery_id implementation
-- pulls the right header; the schema is the same.

CREATE TABLE IF NOT EXISTS chat_webhook_deliveries (
    delivery_id TEXT PRIMARY KEY,
    channel_type TEXT NOT NULL,
    received_at TEXT NOT NULL,
    install_id INTEGER,
    event_type TEXT
);

CREATE INDEX IF NOT EXISTS idx_chat_webhook_deliveries_channel_type
    ON chat_webhook_deliveries(channel_type);
