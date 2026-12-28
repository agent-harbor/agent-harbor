-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- What `ah chat-history sync` has sent to each hub (HSS6;
-- specs/Hub-Synced-Session-Search.md § "`ah chat-history sync`", "What has
-- already been sent"). One row per hub and chat of the device store's tenant
-- and member: the chat's local write time (`last_synced_at`) when the hub
-- acknowledged it, and the hub's decision (`inserted`, `updated` or a skip
-- reason). The sync sends a chat that has no row for the hub or was written
-- after `acked_write_at`. `org_id` and `owner_user_id` are tenant zero and
-- `''`, the one tenant and member of a device's sync state, as in the
-- sync-state tables beside it (migration 20261117000100).
--
-- A device's table: the PostgreSQL twin of this version changes nothing (a
-- hub sends no chats to another hub). Decided 2026-12-18: the table comes from this migration, not from the
-- store's open.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one new table. A build before this migration does not know it.

CREATE TABLE chat_hub_acks (
    hub_url         TEXT NOT NULL,
    org_id          TEXT NOT NULL,
    owner_user_id   TEXT NOT NULL,
    session_id      TEXT NOT NULL,
    acked_write_at  TEXT NOT NULL,
    acked_decision  TEXT NOT NULL,
    PRIMARY KEY (hub_url, org_id, owner_user_id, session_id)
) WITHOUT ROWID;
