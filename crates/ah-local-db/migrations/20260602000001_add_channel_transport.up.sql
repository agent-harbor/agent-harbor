-- M4 (Telegram-Chat initiative): per-channel transport selection.
--
-- Adds the columns the M4 supervisor uses to decide whether a per-bot
-- worker should drive a long-poll loop or simply own the dispatcher and
-- let the webhook handler push updates in.  The webhook columns are
-- nullable because:
--
--   - `webhook_secret` is only populated on the first transport flip to
--     `webhook` (random 32 hex chars).  long-poll-only rows never see it.
--   - `webhook_url` is what we last told Telegram's setWebhook to call.
--     We NULL it after a deleteWebhook flip back to long_poll so the
--     observability surface reflects "no webhook active right now".
--
-- The `production` flag tags a channels row as "this token is the
-- production bot token".  The M4 supervisor refuses to start a long-poll
-- worker for any `production = true` row unless `AH_ALLOW_PROD_LONGPOLL=1`
-- is set in the environment.  This is the defense-in-depth that prevents a
-- developer's `cargo run` from accidentally pulling production updates out
-- from under the live deployment.
--
-- Note: SQLite's ALTER TABLE does not support CHECK constraints on ADDed
-- columns.  The `transport` value is validated at the application layer
-- (StoreChannelUpdate::transport / handle_transport_flip) instead.
ALTER TABLE channels ADD COLUMN transport TEXT NOT NULL DEFAULT 'long_poll';
ALTER TABLE channels ADD COLUMN webhook_secret TEXT;
ALTER TABLE channels ADD COLUMN webhook_url TEXT;
ALTER TABLE channels ADD COLUMN production INTEGER NOT NULL DEFAULT 0;

CREATE INDEX IF NOT EXISTS idx_channels_webhook_secret ON channels(webhook_secret);
