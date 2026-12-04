-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The SQLite twin of the PostgreSQL migration of the same version, which
-- creates the Delegated Agent Layer's seven relations on PostgreSQL for a hub
-- that runs on it (FHA-M4). The SQLite relations already exist; this version
-- brings them to the same shape and rules:
--
-- * The sessions, the audit log and the pending drafts get the organization
--   of their delegated agent as `org_id`, so on a hosted plane each of them
--   takes the forced tenant floor like the agents do. Existing rows are
--   backfilled from `delegated_agents`. An audit row whose agent is gone (the
--   log has no foreign key) keeps '', which no tenant ever sees.
-- * The audit log becomes append-only except retention
--   (specs/Delegated-Agent-Layer.md § "Security model", "Audit trail"): past
--   audit_retention_days a row is deleted, or at the Summary level its payload
--   is replaced by the redaction marker. The trigger refuses any other UPDATE.
--   The marker is the exact text `{"redacted":true}` the store writes
--   (`AUDIT_REDACTION_MARKER` in crates/ah-local-db/src/delegated_agents.rs,
--   which a test compares with this file). The backfill above runs before the
--   trigger exists.

ALTER TABLE delegated_agent_sessions ADD COLUMN org_id TEXT NOT NULL DEFAULT '';
ALTER TABLE delegated_agent_audit_log ADD COLUMN org_id TEXT NOT NULL DEFAULT '';
ALTER TABLE delegated_agent_pending_drafts ADD COLUMN org_id TEXT NOT NULL DEFAULT '';

UPDATE delegated_agent_sessions
   SET org_id = COALESCE(
       (SELECT agent.org_id FROM delegated_agents agent
         WHERE agent.id = delegated_agent_sessions.delegated_agent_id), '');
UPDATE delegated_agent_audit_log
   SET org_id = COALESCE(
       (SELECT agent.org_id FROM delegated_agents agent
         WHERE agent.id = delegated_agent_audit_log.delegated_agent_id), '');
UPDATE delegated_agent_pending_drafts
   SET org_id = COALESCE(
       (SELECT agent.org_id FROM delegated_agents agent
         WHERE agent.id = delegated_agent_pending_drafts.delegated_agent_id), '');

CREATE INDEX delegated_agent_sessions_tenant ON delegated_agent_sessions (org_id);
CREATE INDEX delegated_agent_audit_log_tenant ON delegated_agent_audit_log (org_id);
CREATE INDEX delegated_agent_pending_drafts_tenant ON delegated_agent_pending_drafts (org_id);

CREATE TRIGGER delegated_agent_audit_log_retention_only
BEFORE UPDATE ON delegated_agent_audit_log
WHEN NEW.id IS NOT OLD.id
  OR NEW.delegated_agent_id IS NOT OLD.delegated_agent_id
  OR NEW.session_id IS NOT OLD.session_id
  OR NEW.ts IS NOT OLD.ts
  OR NEW.kind IS NOT OLD.kind
  OR NEW.redactions_applied IS NOT OLD.redactions_applied
  OR NEW.org_id IS NOT OLD.org_id
  OR NEW.payload IS NOT CAST('{"redacted":true}' AS BLOB)
BEGIN
  SELECT RAISE(ABORT, 'delegated_agent_audit_log is append-only: only retention may redact a payload');
END;
