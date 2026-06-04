-- Slack-Chat M4: add an `enterprise_id` column to `chat_org_installs`
-- so the dispatcher can resolve Enterprise Grid org-level installs
-- before falling back to the per-team install.
--
-- Slack Enterprise Grid delivers events that carry BOTH a `team_id`
-- (the workspace inside the Grid) and an `enterprise_id` (the Grid org
-- itself).  A single AH tenant may install at the org level (one
-- `chat_org_installs` row spanning all workspaces in the Grid) AND at
-- specific workspaces (additional rows scoped to individual `team_id`s).
-- The lookup precedence: enterprise_id > team_id.
--
-- For non-Grid installs, `enterprise_id` is NULL and the lookup falls
-- through to the existing `platform_org_id = team_id` path.

ALTER TABLE chat_org_installs ADD COLUMN enterprise_id TEXT;

-- Index for the enterprise-first lookup.  We don't make this UNIQUE
-- because the existing `idx_chat_org_installs_active_unique` already
-- enforces uniqueness on (channel_type, platform_org_id, tenant_id) and
-- the enterprise-only case is captured by the platform_org_id column
-- (callers store the Grid `enterprise_id` value there when installing
-- at the org level).  This index is a partial index over the rows that
-- actually carry an enterprise_id so the scan is cheap.
CREATE INDEX IF NOT EXISTS idx_chat_org_installs_enterprise_id
    ON chat_org_installs(channel_type, enterprise_id)
    WHERE enterprise_id IS NOT NULL AND revoked_at IS NULL;
