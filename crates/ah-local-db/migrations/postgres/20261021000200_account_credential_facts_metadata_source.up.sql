-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Credential facts derived from local metadata (specs/Account-Limits-Dashboard.md
-- § account_credential_facts; milestone AL6). Widens the source list of
-- account_credential_facts with 'credential_metadata'; see the SQLite
-- migration of the same version.
ALTER TABLE account_credential_facts DROP CONSTRAINT account_credential_facts_source_check;

ALTER TABLE account_credential_facts ADD CONSTRAINT account_credential_facts_source_check
    CHECK (source IN ('proxy_header', 'proxy_body', 'provider_api', 'browser_page',
    'agent_output', 'legacy_accounts_toml', 'credential_metadata'));
