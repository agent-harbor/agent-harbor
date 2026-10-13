-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261013000001_execution_profiles. Every published execution
-- profile revision and binding pin is lost; the profiles' configuration is
-- unaffected.

DROP TRIGGER IF EXISTS execution_profile_binding_revisions_no_delete;

DROP TRIGGER IF EXISTS execution_profile_binding_revisions_no_update;

DROP INDEX IF EXISTS idx_execution_profile_binding_revisions_profile;

DROP TABLE IF EXISTS execution_profile_binding_revisions;

DROP TABLE IF EXISTS execution_profile_bindings;

DROP TRIGGER IF EXISTS execution_profile_revisions_no_delete;

DROP TRIGGER IF EXISTS execution_profile_revisions_no_update;

DROP INDEX IF EXISTS idx_execution_profile_revisions_name;

DROP TABLE IF EXISTS execution_profile_revisions;
