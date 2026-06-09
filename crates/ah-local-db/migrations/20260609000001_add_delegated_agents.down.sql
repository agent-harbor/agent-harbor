-- Reverse of F.1 Delegated Agent Layer schema migration.
DROP INDEX IF EXISTS delegated_agent_pending_drafts_notification;
DROP INDEX IF EXISTS delegated_agent_pending_drafts_da;
DROP TABLE IF EXISTS delegated_agent_pending_drafts;

DROP INDEX IF EXISTS delegated_agent_audit_log_kind;
DROP INDEX IF EXISTS delegated_agent_audit_log_session;
DROP INDEX IF EXISTS delegated_agent_audit_log_da;
DROP TABLE IF EXISTS delegated_agent_audit_log;

DROP INDEX IF EXISTS delegated_agent_sessions_expiry;
DROP INDEX IF EXISTS delegated_agent_sessions_scope;
DROP TABLE IF EXISTS delegated_agent_sessions;

DROP INDEX IF EXISTS delegated_agent_workspace_templates_tenant;
DROP TABLE IF EXISTS delegated_agent_workspace_templates;

DROP INDEX IF EXISTS delegated_agents_workspace;
DROP INDEX IF EXISTS delegated_agents_tenant;
DROP TABLE IF EXISTS delegated_agents;
