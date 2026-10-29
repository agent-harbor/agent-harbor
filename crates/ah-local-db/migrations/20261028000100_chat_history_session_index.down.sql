-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261028000100_chat_history_session_index. The tables themselves
-- stay: `EncryptedChatHistoryStore::ensure_schema` creates them as well, and
-- they may hold the daemon's history.

DROP INDEX IF EXISTS idx_chat_blind_index_org_token;
DROP INDEX IF EXISTS idx_chat_sessions_org_updated;
ALTER TABLE chat_blind_index DROP COLUMN org_id;
ALTER TABLE chat_sessions DROP COLUMN index_source_seq;
ALTER TABLE chat_sessions DROP COLUMN org_id;
