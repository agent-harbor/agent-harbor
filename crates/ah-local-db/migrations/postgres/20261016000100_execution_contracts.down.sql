-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261016000100_execution_contracts. Every admitted contract is
-- lost; sessions launched afterwards run without one, as before admission.

DROP TABLE IF EXISTS execution_contracts;

DROP FUNCTION IF EXISTS execution_contracts_immutable();
