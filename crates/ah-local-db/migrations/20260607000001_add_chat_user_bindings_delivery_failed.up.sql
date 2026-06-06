-- Email-Channel M2: add `delivery_failed_at` column to
-- `chat_user_bindings`.  Used by the email adapter's bounce handler
-- (`adapters/email/bounce.rs`) to record hard-bounce events; the
-- dispatcher's outbound suppression path consults this column before
-- invoking `EmailApiClient::send_message` to skip sending to addresses
-- that have already bounced.
--
-- The column is nullable TEXT (RFC 3339 timestamp).  An active binding
-- whose `delivery_failed_at` is non-NULL is still routable for inbound
-- traffic (so the user can still send `/bind` to re-establish), but
-- outbound replies are suppressed at the dispatcher layer.
--
-- Schema additions for other adapters (Slack `needs_reauth`, etc.) live
-- in `install_metadata` JSON columns on the `chat_org_installs` table
-- rather than promoted to typed columns; for Email we promote because
-- the suppression path is hot (every outbound consults this) and a
-- typed column is faster than a JSON parse per send.

ALTER TABLE chat_user_bindings ADD COLUMN delivery_failed_at TEXT;
