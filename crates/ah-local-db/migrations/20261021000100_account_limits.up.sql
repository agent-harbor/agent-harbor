-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Account limits dashboard storage (specs/Account-Limits-Dashboard.md
-- § Data model; milestone AL1 of
-- milestones/2026-10-21-Account-Limits-Dashboard.milestones.org). Every row
-- belongs to one organization (`org_id`); the open server's single user is
-- organization zero. Times are Unix milliseconds. No column holds secret
-- material: no token, cookie, code or provider response body.
--
-- account_limit_windows: the latest state of each usage-limit window of each
-- account, one row per (org_id, account_id, window_kind, scope). This is what
-- the dashboard reads. `account_id` is `<agent>:<name>` of the credential
-- registry. `scope` narrows the window ('' = account-wide). `used_percent`
-- is the used share, 0-100, above 100 while a limit is exceeded.
-- `observed_at_ms` is skew-corrected. The row holds the values of the
-- observation with the greatest merge key (`ah_account_limits::merge`);
-- `observation_id` names it.
--
-- account_limit_observations: append-only history, with the window columns
-- plus `observed_at_raw_ms` (the observing device's clock), `reset_basis`
-- ('absolute' or 'relative'), `local_seq` (strictly increasing per observing
-- device, for synchronization), `received_at_ms` (when this database stored
-- it) and `future_skew` (1 when the corrected observation time lay more than
-- 60 s in this database's future; such a row never becomes a latest row).
-- `observation_id` is a ULID, unique per organization, so a replayed
-- observation is stored once.
--
-- account_credential_facts: credential expiry and health, latest per
-- (org_id, account_id, device_id): expiry is a property of each device's
-- credential lineage and is never merged across devices. `factors_json`
-- lists enrolled factors as {kind, label, enrolled_at}; never a seed, code
-- or secret.
--
-- account_limit_collector_state: refresh scheduler bookkeeping, one row per
-- (org_id, account_id, collector), local to the device and never
-- synchronized. `last_error_code` is a typed code, never a response body.
--
-- account_limit_sync_cursors: on a device, its progress against one server
-- (`server_id`): the last local_seq the server acknowledged, the pull cursor,
-- the clock skew the server last reported and the last contact.
--
-- account_limit_sync_devices: on a server, its progress ingesting one device:
-- the last local_seq ingested, the smoothed clock skew and the last contact.
CREATE TABLE account_limit_windows (
    org_id TEXT NOT NULL,
    account_id TEXT NOT NULL CHECK (length(account_id) >= 3),
    agent TEXT NOT NULL,
    limit_provider TEXT NOT NULL CHECK (limit_provider IN ('anthropic', 'anthropic-api',
        'openai-chatgpt', 'openai-api', 'google-code-assist', 'google-api', 'github-copilot',
        'cursor', 'xai', 'openrouter', 'deepseek', 'moonshot', 'zai', 'qwen', 'unknown')),
    window_kind TEXT NOT NULL CHECK (window_kind IN ('rolling_5h', 'weekly', 'daily', 'monthly',
        'per_minute', 'credits', 'overage', 'other')),
    scope TEXT NOT NULL DEFAULT '',
    label TEXT,
    used_percent REAL CHECK (used_percent IS NULL OR used_percent >= 0),
    used REAL,
    limit_value REAL,
    unit TEXT,
    status TEXT NOT NULL CHECK (status IN ('ok', 'warning', 'limited', 'unknown')),
    reset_at_ms INTEGER,
    window_seconds INTEGER CHECK (window_seconds IS NULL OR window_seconds > 0),
    observed_at_ms INTEGER NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('proxy_header', 'proxy_body', 'provider_api',
        'browser_page', 'agent_output', 'legacy_accounts_toml')),
    source_detail TEXT,
    device_id TEXT NOT NULL CHECK (length(device_id) >= 1),
    observation_id TEXT NOT NULL CHECK (length(observation_id) = 26),
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, account_id, window_kind, scope)
);

CREATE INDEX idx_account_limit_windows_org_updated
    ON account_limit_windows (org_id, updated_at_ms);

CREATE TABLE account_limit_observations (
    org_id TEXT NOT NULL,
    observation_id TEXT NOT NULL CHECK (length(observation_id) = 26),
    account_id TEXT NOT NULL CHECK (length(account_id) >= 3),
    agent TEXT NOT NULL,
    limit_provider TEXT NOT NULL CHECK (limit_provider IN ('anthropic', 'anthropic-api',
        'openai-chatgpt', 'openai-api', 'google-code-assist', 'google-api', 'github-copilot',
        'cursor', 'xai', 'openrouter', 'deepseek', 'moonshot', 'zai', 'qwen', 'unknown')),
    window_kind TEXT NOT NULL CHECK (window_kind IN ('rolling_5h', 'weekly', 'daily', 'monthly',
        'per_minute', 'credits', 'overage', 'other')),
    scope TEXT NOT NULL DEFAULT '',
    label TEXT,
    used_percent REAL CHECK (used_percent IS NULL OR used_percent >= 0),
    used REAL,
    limit_value REAL,
    unit TEXT,
    status TEXT NOT NULL CHECK (status IN ('ok', 'warning', 'limited', 'unknown')),
    reset_at_ms INTEGER,
    window_seconds INTEGER CHECK (window_seconds IS NULL OR window_seconds > 0),
    observed_at_ms INTEGER NOT NULL,
    observed_at_raw_ms INTEGER NOT NULL,
    reset_basis TEXT NOT NULL CHECK (reset_basis IN ('absolute', 'relative')),
    source TEXT NOT NULL CHECK (source IN ('proxy_header', 'proxy_body', 'provider_api',
        'browser_page', 'agent_output', 'legacy_accounts_toml')),
    source_detail TEXT,
    device_id TEXT NOT NULL CHECK (length(device_id) >= 1),
    local_seq INTEGER NOT NULL CHECK (local_seq >= 1),
    received_at_ms INTEGER NOT NULL,
    future_skew INTEGER NOT NULL DEFAULT 0 CHECK (future_skew IN (0, 1)),
    PRIMARY KEY (org_id, observation_id),
    UNIQUE (org_id, device_id, local_seq)
);

CREATE INDEX idx_account_limit_observations_window
    ON account_limit_observations (org_id, account_id, window_kind, scope, observed_at_ms);

CREATE TABLE account_credential_facts (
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
        'browser_page', 'agent_output', 'legacy_accounts_toml')),
    observation_id TEXT NOT NULL CHECK (length(observation_id) = 26),
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, account_id, device_id)
);

CREATE TABLE account_limit_collector_state (
    org_id TEXT NOT NULL,
    account_id TEXT NOT NULL CHECK (length(account_id) >= 3),
    collector TEXT NOT NULL CHECK (length(collector) >= 1),
    next_due_at_ms INTEGER,
    last_attempt_at_ms INTEGER,
    last_success_at_ms INTEGER,
    consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
    backoff_until_ms INTEGER,
    last_outcome TEXT CHECK (last_outcome IS NULL OR last_outcome IN ('ok', 'signed_out',
        'invalid', 'throttled', 'drift', 'unsupported', 'error')),
    last_error_code TEXT,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, account_id, collector)
);

CREATE INDEX idx_account_limit_collector_state_due
    ON account_limit_collector_state (org_id, next_due_at_ms);

CREATE TABLE account_limit_sync_cursors (
    org_id TEXT NOT NULL,
    server_id TEXT NOT NULL CHECK (length(server_id) >= 1),
    last_acked_local_seq INTEGER NOT NULL DEFAULT 0 CHECK (last_acked_local_seq >= 0),
    last_pulled_cursor TEXT,
    clock_skew_ms INTEGER NOT NULL DEFAULT 0,
    last_contact_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, server_id)
);

CREATE TABLE account_limit_sync_devices (
    org_id TEXT NOT NULL,
    device_id TEXT NOT NULL CHECK (length(device_id) >= 1),
    last_ingested_local_seq INTEGER NOT NULL DEFAULT 0 CHECK (last_ingested_local_seq >= 0),
    clock_skew_ms INTEGER NOT NULL DEFAULT 0,
    last_seen_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, device_id)
);
