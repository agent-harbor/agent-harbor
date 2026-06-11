DROP INDEX IF EXISTS ix_dao_cost_ledger_agent;
DROP TABLE IF EXISTS delegated_agent_cost_ledger;
DROP INDEX IF EXISTS ix_dao_counters_agent;
DROP TABLE IF EXISTS delegated_agent_outbound_counters;
-- Cannot drop columns in sqlite without table rebuild; intentionally
-- leave `paused_due_to_cost_budget` in place on a DOWN migration so
-- redo/undo cycles don't lose audit context.
