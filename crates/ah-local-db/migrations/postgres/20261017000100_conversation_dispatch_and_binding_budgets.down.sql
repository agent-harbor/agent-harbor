-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261017000100_conversation_dispatch_and_binding_budgets.
-- Conversation dispatch state and binding budgets are lost, and the
-- `binding` column of every admitted contract with it. A contract admitted
-- for a `conversation` caller violates the restored caller-kind CHECK, so
-- the revert is then refused rather than silently dropping that record.

DROP TABLE IF EXISTS conversation_dispatches;

DROP TABLE IF EXISTS binding_budgets;

DROP INDEX IF EXISTS idx_execution_contracts_binding;

ALTER TABLE execution_contracts DROP CONSTRAINT IF EXISTS execution_contracts_binding_check;

ALTER TABLE execution_contracts DROP COLUMN IF EXISTS binding;

ALTER TABLE execution_contracts DROP CONSTRAINT execution_contracts_caller_kind_check;

ALTER TABLE execution_contracts ADD CONSTRAINT execution_contracts_caller_kind_check
    CHECK (caller_kind = ANY (ARRAY[
        'manual'::text, 'schedule'::text, 'delegated-agent'::text, 'sub-session'::text,
        'operation'::text]));
