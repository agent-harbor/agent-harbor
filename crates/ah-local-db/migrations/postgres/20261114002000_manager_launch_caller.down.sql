-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261114002000_manager_launch_caller. A contract admitted for a
-- `manager` caller cannot be represented by the previous shape, so it
-- violates the restored caller-kind CHECK and the revert is refused rather
-- than silently dropping that launch record.

ALTER TABLE execution_contracts DROP CONSTRAINT execution_contracts_caller_kind_check;

ALTER TABLE execution_contracts ADD CONSTRAINT execution_contracts_caller_kind_check
    CHECK (caller_kind = ANY (ARRAY[
        'manual'::text, 'schedule'::text, 'delegated-agent'::text, 'sub-session'::text,
        'operation'::text, 'conversation'::text]));
