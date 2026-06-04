-- Reverse Slack-Chat M4's enterprise_id column.
DROP INDEX IF EXISTS idx_chat_org_installs_enterprise_id;
ALTER TABLE chat_org_installs DROP COLUMN enterprise_id;
