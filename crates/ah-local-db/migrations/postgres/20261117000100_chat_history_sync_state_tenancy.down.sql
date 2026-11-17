-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261117000100_chat_history_sync_state_tenancy.

DROP TABLE chat_session_aliases;
DROP TABLE chat_accounts;
DROP TABLE chat_sync_account_throttle;
DROP TABLE chat_sync_accounts;
DROP TABLE chat_sync_listings;
DROP TABLE chat_sync_conversations;
DROP TABLE chat_backfill_cursors;
