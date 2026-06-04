-- Reverse GitHub-Channel M1's chat_webhook_deliveries schema.
DROP INDEX IF EXISTS idx_chat_webhook_deliveries_channel_type;
DROP TABLE IF EXISTS chat_webhook_deliveries;
