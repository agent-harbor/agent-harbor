-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Reverts 20261016000101_session_account_affinity: the sessions table loses
-- its account-affinity columns (the bindings and lineage are dropped with
-- them).

DROP INDEX IF EXISTS idx_sessions_org_account_status;
ALTER TABLE sessions DROP COLUMN history_exposed_repositories;
ALTER TABLE sessions DROP COLUMN effective_allowed_accounts;
ALTER TABLE sessions DROP COLUMN effective_allowed_providers;
ALTER TABLE sessions DROP COLUMN account_lineage;
ALTER TABLE sessions DROP COLUMN associated_provider;
ALTER TABLE sessions DROP COLUMN associated_account;
