-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261028000100_chat_history_session_index.

DROP TABLE chat_blind_index;
DROP TABLE chat_sessions;
DROP TABLE chat_history_meta;
