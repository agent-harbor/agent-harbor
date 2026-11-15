-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The Manager as a launch caller: a session the server spawns for one
-- evaluation of the Manager (specs/Manager-Agent.md § The seed, "the fresh
-- spawn host") is admitted like any task, with caller `manager`
-- (specs/Execution-Profiles.md § Admission, "Callers").

ALTER TABLE execution_contracts DROP CONSTRAINT execution_contracts_caller_kind_check;

ALTER TABLE execution_contracts ADD CONSTRAINT execution_contracts_caller_kind_check
    CHECK (caller_kind = ANY (ARRAY[
        'manual'::text, 'schedule'::text, 'delegated-agent'::text, 'sub-session'::text,
        'operation'::text, 'conversation'::text, 'manager'::text]));
