-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261122000100_session_recovery_instruction_delivery.

DROP INDEX idx_session_recovery_attempts_instruction;
ALTER TABLE session_recovery_attempts DROP COLUMN replacement_fenced_at;
ALTER TABLE session_recovery_attempts DROP COLUMN replacement_fence_id;
ALTER TABLE session_recovery_attempts DROP COLUMN instruction_delivery_evidence_json;
ALTER TABLE session_recovery_attempts DROP COLUMN instruction_delivery;
ALTER TABLE session_recovery_attempts DROP COLUMN instruction_json;
