-- M7 (Telegram-Chat initiative) — Slice 1: group-chat room bindings,
-- forward-compatible org-install layer (empty for Telegram), and the
-- RBAC mappings table (empty default policy for Telegram).
--
-- Three tables land together:
--
--   chat_room_bindings   — per-room pinning of a group chat to a single
--                          (tenant_id, workspace_id) pair.  Created by
--                          the M7 `/connect <token>` (Flow A) or in-room
--                          picker (Flow B, Slice 2) and consulted by the
--                          dispatcher on every group inbound to find
--                          the bound workspace.  Unique while active.
--
--   chat_org_installs    — forward-compatible per-tenant install of the
--                          bot in a network "org" (Slack workspace,
--                          Discord guild, Teams Azure AD tenant, Zulip
--                          realm).  Empty for Telegram; the dispatcher
--                          special-cases channel_type='telegram' to skip
--                          the lookup.  Lands now so the first non-
--                          Telegram adapter does not need a schema bump.
--
--   chat_rbac_mappings   — forward-compatible per-workspace platform-
--                          role → AH-workspace-role policy.  Empty
--                          default = "every room member can invoke the
--                          agent + the agent acts as the workspace's
--                          service account".  Stricter policies opt in
--                          by populating this table.

CREATE TABLE IF NOT EXISTS chat_room_bindings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_type TEXT NOT NULL,
    platform_chat_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    bound_by_ah_user_id TEXT NOT NULL,
    bound_at TEXT NOT NULL,
    revoked_at TEXT
);

-- A room is pinned to exactly one workspace.  The uniqueness is on
-- (channel_type, platform_chat_id) ONLY (NOT (..., tenant_id)) per the
-- spec — see External-Conversation-Routing.md §"chat_room_bindings".
-- Revoked rows are excluded so a room can be re-bound after revoke
-- without manual cleanup.
CREATE UNIQUE INDEX IF NOT EXISTS idx_chat_room_bindings_active_unique
    ON chat_room_bindings(channel_type, platform_chat_id)
    WHERE revoked_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_chat_room_bindings_workspace
    ON chat_room_bindings(workspace_id);
CREATE INDEX IF NOT EXISTS idx_chat_room_bindings_tenant
    ON chat_room_bindings(tenant_id);

-- Forward-compat: per-tenant install of the bot in a network "org".
-- Empty for Telegram (the `channels` row IS the install — telegram has
-- no org layer above the chat); the dispatcher special-cases
-- channel_type='telegram' to skip the lookup.
CREATE TABLE IF NOT EXISTS chat_org_installs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id TEXT NOT NULL REFERENCES channels(id),
    channel_type TEXT NOT NULL,
    platform_org_id TEXT NOT NULL,
    platform_base_url TEXT,
    access_token_enc BLOB NOT NULL,
    tenant_id TEXT NOT NULL,
    installed_by_ah_user_id TEXT NOT NULL,
    installed_at TEXT NOT NULL,
    revoked_at TEXT,
    install_metadata TEXT
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_chat_org_installs_active_unique
    ON chat_org_installs(channel_type, platform_org_id, tenant_id)
    WHERE revoked_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_chat_org_installs_tenant
    ON chat_org_installs(tenant_id);

-- Forward-compat: per-workspace platform-role → AH-workspace-role
-- policy.  Empty default = "everyone in the bound room can invoke + the
-- agent acts as the workspace's service account".
CREATE TABLE IF NOT EXISTS chat_rbac_mappings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    tenant_id TEXT NOT NULL,
    workspace_id TEXT,
    channel_type TEXT NOT NULL,
    platform_role TEXT NOT NULL,
    ah_workspace_role TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_chat_rbac_mappings_workspace
    ON chat_rbac_mappings(tenant_id, workspace_id, channel_type);
