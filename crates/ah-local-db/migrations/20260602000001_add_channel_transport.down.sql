DROP INDEX IF EXISTS idx_channels_webhook_secret;
ALTER TABLE channels DROP COLUMN production;
ALTER TABLE channels DROP COLUMN webhook_url;
ALTER TABLE channels DROP COLUMN webhook_secret;
ALTER TABLE channels DROP COLUMN transport;
