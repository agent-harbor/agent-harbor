-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP TABLE IF EXISTS delegated_agent_pending_drafts;
DROP TABLE IF EXISTS delegated_agent_outbound_counters;
DROP TABLE IF EXISTS delegated_agent_cost_ledger;
DROP TRIGGER IF EXISTS delegated_agent_audit_log_retention_only ON delegated_agent_audit_log;
DROP FUNCTION IF EXISTS delegated_agent_audit_log_retention_only();
DROP TABLE IF EXISTS delegated_agent_audit_log;
DROP TABLE IF EXISTS delegated_agent_sessions;
DROP TABLE IF EXISTS delegated_agent_workspace_templates;
DROP TABLE IF EXISTS delegated_agents;
