-- GitHub-Channel M1 (and forward-compatible base for GitLab/JIRA/Linear/
-- Zulip/...): project / repo / space pinned to a workspace.
--
-- The chat_room_bindings table from Telegram-Chat M7 covers
-- SlidingWindow networks where the chat room is the conversation unit.
-- BoundedThread networks (issue trackers, code-collab) pin at the
-- project / repo / stream level instead — individual issues / PRs /
-- pages inherit from the parent.  See External-Conversation-Routing.md
-- §"chat_project_bindings" for the rationale.
--
-- Resolution order on inbound (per the spec):
--   1. explicit chat_room_bindings row (rare per-thread override)
--   2. chat_project_bindings row (the common case)
--   3. no binding (silent or hint)
--
-- The primary lookup key is (channel_type, platform_project_id).
-- platform_project_id MUST be the network's numeric / UUID id (never
-- a human-readable path) so renames don't break the binding.  The
-- display-friendly path lives in platform_project_path and is updated
-- from the network's rename / transfer webhooks (M2 of the GitHub
-- adapter wires that path).

CREATE TABLE IF NOT EXISTS chat_project_bindings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_type TEXT NOT NULL,
    platform_project_id TEXT NOT NULL,
    platform_project_path TEXT,
    tenant_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    bound_by_ah_user_id TEXT NOT NULL,
    bound_at TEXT NOT NULL,
    revoked_at TEXT
);

-- A project / repo is pinned to exactly one workspace while active.
-- Revoked rows are excluded so a project can be re-bound after revoke
-- without manual cleanup (mirrors chat_room_bindings convention).
CREATE UNIQUE INDEX IF NOT EXISTS idx_chat_project_bindings_active_unique
    ON chat_project_bindings(channel_type, platform_project_id)
    WHERE revoked_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_chat_project_bindings_workspace
    ON chat_project_bindings(workspace_id);
CREATE INDEX IF NOT EXISTS idx_chat_project_bindings_tenant
    ON chat_project_bindings(tenant_id);
