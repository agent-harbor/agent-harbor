-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP TRIGGER IF EXISTS delegated_agent_audit_log_retention_only;
DROP INDEX IF EXISTS delegated_agent_pending_drafts_tenant;
DROP INDEX IF EXISTS delegated_agent_audit_log_tenant;
DROP INDEX IF EXISTS delegated_agent_sessions_tenant;
ALTER TABLE delegated_agent_pending_drafts DROP COLUMN org_id;
ALTER TABLE delegated_agent_audit_log DROP COLUMN org_id;
ALTER TABLE delegated_agent_sessions DROP COLUMN org_id;
