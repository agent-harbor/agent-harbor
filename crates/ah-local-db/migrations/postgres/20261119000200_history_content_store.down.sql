-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261119000200_history_content_store. The extensions stay: other
-- objects may use them, and an extension installed by a trusted-extension
-- login cannot always be dropped by it. The sealed FSA5 index of
-- 20261028000100_chat_history_session_index was never dropped by the up
-- migration, so there is nothing to recreate.

DROP TABLE history_sync_cursors;
DROP TABLE conversations;
DROP FUNCTION ah_history_fold(text);
DROP FUNCTION ah_history_unaccent(text);
