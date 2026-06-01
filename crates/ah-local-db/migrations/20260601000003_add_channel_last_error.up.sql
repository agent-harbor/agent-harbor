-- M3 (Telegram-Chat initiative): per-bot observability.
--
-- The supervisor's per-bot worker records terminal-error context (e.g. the
-- HTTP 409 token-conflict that flips the row to `status = 'errored'`) here
-- so the manager-facing `/api/v1/manager/bots/stats` endpoint can surface
-- the most recent failure without scraping logs.
--
-- Both columns are nullable: a healthy row's last_error stays NULL until a
-- worker hits a fatal failure.  A successful restart (status flipped back
-- to `active`) leaves the stored last_error in place as audit history; the
-- column is cleared only when the row is explicitly re-saved with a new
-- error string or the row is deleted.
ALTER TABLE channels ADD COLUMN last_error TEXT;
ALTER TABLE channels ADD COLUMN last_error_at TEXT;
