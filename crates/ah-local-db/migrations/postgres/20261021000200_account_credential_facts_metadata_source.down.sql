-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Back to the AL1 source list; facts derived from local metadata are dropped
-- and derived again after an upgrade.
DELETE FROM account_credential_facts WHERE source = 'credential_metadata';

ALTER TABLE account_credential_facts DROP CONSTRAINT account_credential_facts_source_check;

ALTER TABLE account_credential_facts ADD CONSTRAINT account_credential_facts_source_check
    CHECK (source IN ('proxy_header', 'proxy_body', 'provider_api', 'browser_page',
    'agent_output', 'legacy_accounts_toml'));
