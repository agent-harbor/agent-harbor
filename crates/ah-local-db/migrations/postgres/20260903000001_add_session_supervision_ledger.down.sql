-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP TRIGGER IF EXISTS trg_session_obligation_capsule_immutable ON session_obligations;
DROP FUNCTION IF EXISTS reject_session_obligation_capsule_mutation();
DROP INDEX IF EXISTS idx_executor_session_assignments_operation;
DROP INDEX IF EXISTS idx_executor_session_assignments_session;
DROP TABLE IF EXISTS executor_session_assignments;
DROP INDEX IF EXISTS idx_session_continuations_claim;
DROP INDEX IF EXISTS idx_session_continuations_source;
DROP TABLE IF EXISTS session_continuation_operations;
DROP INDEX IF EXISTS idx_session_recovery_attempts_session;
DROP TABLE IF EXISTS session_recovery_attempts;
DROP INDEX IF EXISTS idx_session_obligations_executor;
DROP INDEX IF EXISTS idx_session_obligations_claim_lease;
DROP INDEX IF EXISTS idx_session_obligations_recovery_scan;
DROP TABLE IF EXISTS session_obligations;
