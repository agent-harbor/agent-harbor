-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Durable session-to-account affinity (RAR-AREQ6, milestone RAR4;
-- specs/Credentials-Management.md "Session-to-Account Affinity and
-- Persistence"). Providers partition prompt caches per account, so a session
-- keeps the account it was bound to across fork, crash restore and executor
-- migration, and its repository LLM policy (with the cumulative history taint)
-- travels with it.
--
-- * `associated_account` / `associated_provider`: the account label (never
--   credential material) the session is bound to and its upstream provider.
--   NULL for a session on ambient or custom-endpoint credentials and for rows
--   written before this migration.
-- * `account_lineage`: JSON array of {account, provider?, reason, at_ms}
--   bindings, oldest first (ah_domain_types::AccountLineageEntry).
-- * `effective_allowed_providers` / `effective_allowed_accounts`: JSON arrays
--   of the session's EffectiveProviders(S) / EffectiveAccounts(S); NULL means
--   unrestricted.
-- * `history_exposed_repositories`: JSON array of GovernedRepos(S), the
--   repositories whose code is in the transcript; a fork or resume inherits it.
--
-- The index serves the live per-account session count that feeds
-- AccountCandidate.concurrent_sessions at launch.

ALTER TABLE sessions ADD COLUMN associated_account TEXT;
ALTER TABLE sessions ADD COLUMN associated_provider TEXT;
ALTER TABLE sessions ADD COLUMN account_lineage TEXT NOT NULL DEFAULT '[]';
ALTER TABLE sessions ADD COLUMN effective_allowed_providers TEXT;
ALTER TABLE sessions ADD COLUMN effective_allowed_accounts TEXT;
ALTER TABLE sessions ADD COLUMN history_exposed_repositories TEXT NOT NULL DEFAULT '[]';

CREATE INDEX idx_sessions_org_account_status
    ON sessions (org_id, associated_account, status);
