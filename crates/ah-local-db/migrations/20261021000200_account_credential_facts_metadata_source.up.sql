-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Credential facts derived from local metadata (specs/Account-Limits-Dashboard.md
-- § account_credential_facts; milestone AL6 of
-- milestones/2026-10-21-Account-Limits-Dashboard.milestones.org). The daemon
-- derives each account's expiry facts from its own registry, the stored
-- credential's expiry fields and the factor sidecars, and records them with
-- `source = 'credential_metadata'`. The AL1 table refused that spelling, and
-- SQLite cannot alter a CHECK constraint, so the table is rebuilt with the
-- same columns and the widened source list; every row is copied unchanged.
-- No column holds secret material.
CREATE TABLE account_credential_facts_al6 (
    org_id TEXT NOT NULL,
    account_id TEXT NOT NULL CHECK (length(account_id) >= 3),
    device_id TEXT NOT NULL CHECK (length(device_id) >= 1),
    signed_in TEXT NOT NULL CHECK (signed_in IN ('signed_in', 'signed_out', 'invalid',
        'unknown')),
    credential_kind TEXT CHECK (credential_kind IS NULL OR credential_kind IN ('static-key',
        'long-lived-issued-token', 'rotating-token', 'browser-session')),
    access_expires_at_ms INTEGER,
    refresh_expires_at_ms INTEGER,
    issued_token_expires_at_ms INTEGER,
    session_expires_at_ms INTEGER,
    plan_tier TEXT,
    last_verified_at_ms INTEGER,
    last_verify_result TEXT CHECK (last_verify_result IS NULL OR last_verify_result IN (
        'success', 'expired', 'invalid', 'error', 'skipped')),
    refresh_urgency TEXT CHECK (refresh_urgency IS NULL OR refresh_urgency IN ('none',
        'rotation-due', 'expiry-re-login', 'reactive-invalidation')),
    factors_json TEXT NOT NULL DEFAULT '[]',
    observed_at_ms INTEGER NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('proxy_header', 'proxy_body', 'provider_api',
        'browser_page', 'agent_output', 'legacy_accounts_toml', 'credential_metadata')),
    observation_id TEXT NOT NULL CHECK (length(observation_id) = 26),
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, account_id, device_id)
);

INSERT INTO account_credential_facts_al6 (org_id, account_id, device_id, signed_in,
    credential_kind, access_expires_at_ms, refresh_expires_at_ms, issued_token_expires_at_ms,
    session_expires_at_ms, plan_tier, last_verified_at_ms, last_verify_result, refresh_urgency,
    factors_json, observed_at_ms, source, observation_id, updated_at_ms)
SELECT org_id, account_id, device_id, signed_in, credential_kind, access_expires_at_ms,
    refresh_expires_at_ms, issued_token_expires_at_ms, session_expires_at_ms, plan_tier,
    last_verified_at_ms, last_verify_result, refresh_urgency, factors_json, observed_at_ms,
    source, observation_id, updated_at_ms
FROM account_credential_facts;

DROP TABLE account_credential_facts;

ALTER TABLE account_credential_facts_al6 RENAME TO account_credential_facts;
