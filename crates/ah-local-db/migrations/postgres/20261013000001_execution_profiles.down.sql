-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261013000001_execution_profiles. Every published execution
-- profile revision and binding pin is lost; the profiles' configuration is
-- unaffected.

DROP TABLE IF EXISTS execution_profile_binding_revisions;

DROP TABLE IF EXISTS execution_profile_bindings;

DROP TABLE IF EXISTS execution_profile_revisions;

DROP FUNCTION IF EXISTS execution_profile_history_immutable();
