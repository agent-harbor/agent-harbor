-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261207000100_session_recovery_evidence.

ALTER TABLE session_recovery_attempts DROP COLUMN evidence_record_id;
DROP TABLE session_recovery_evidence;
