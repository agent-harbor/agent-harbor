-- Channel message history.
--
-- Backs the Telegram (and future Slack/email) chat dispatcher in
-- ah-rest-server.  Each row is one message in one chat, in one direction.
-- The dispatcher writes inbound rows when it receives an InboundMessage from
-- a CommunicationChannel; the channel router writes outbound rows when an
-- agent's reply is forwarded back to the user.
--
-- Sessions: `session_id` is a soft link to the agent session that "owns"
-- this message, used by `ah messages list` to scope results to the current
-- conversation. NULL means the row was persisted before a session was
-- resolved (e.g., the first inbound after an idle gap, before the dispatcher
-- spawns the agent).

CREATE TABLE IF NOT EXISTS channel_messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    tenant_id TEXT NOT NULL,
    channel_type TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    external_message_id TEXT,
    timestamp INTEGER NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('inbound', 'outbound')),
    sender TEXT NOT NULL,
    content TEXT NOT NULL,
    session_id TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_channel_messages_conv
    ON channel_messages(channel_type, conversation_id, timestamp);
CREATE INDEX IF NOT EXISTS idx_channel_messages_tenant
    ON channel_messages(tenant_id);
CREATE INDEX IF NOT EXISTS idx_channel_messages_session
    ON channel_messages(session_id);
