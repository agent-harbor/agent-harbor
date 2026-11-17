-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261117000100_chat_history_sync_state_tenancy. The tables
-- themselves stay: `EncryptedChatHistoryStore::ensure_schema` creates them as
-- well, and they may hold the daemon's sync state.

ALTER TABLE chat_session_aliases DROP COLUMN owner_user_id;
ALTER TABLE chat_session_aliases DROP COLUMN org_id;
ALTER TABLE chat_accounts DROP COLUMN owner_user_id;
ALTER TABLE chat_accounts DROP COLUMN org_id;
ALTER TABLE chat_sync_account_throttle DROP COLUMN owner_user_id;
ALTER TABLE chat_sync_account_throttle DROP COLUMN org_id;
ALTER TABLE chat_sync_accounts DROP COLUMN owner_user_id;
ALTER TABLE chat_sync_accounts DROP COLUMN org_id;
ALTER TABLE chat_sync_listings DROP COLUMN owner_user_id;
ALTER TABLE chat_sync_listings DROP COLUMN org_id;
ALTER TABLE chat_sync_conversations DROP COLUMN owner_user_id;
ALTER TABLE chat_sync_conversations DROP COLUMN org_id;
ALTER TABLE chat_backfill_cursors DROP COLUMN owner_user_id;
ALTER TABLE chat_backfill_cursors DROP COLUMN org_id;
