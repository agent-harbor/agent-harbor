-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The Kimi Code membership as a limit provider
-- (specs/Account-Limits-Dashboard.md, milestone AL32;
-- specs/Account-Onboarding.md OB7). Moonshot sells two products: `moonshot`
-- is the pay-as-you-go Kimi API Platform, and `kimi-code` is the
-- coding-plan membership, whose key the platform's endpoints refuse. The
-- AL29 tables refuse the `kimi-code` spelling of `LimitProvider::KimiCode`,
-- and SQLite cannot alter a CHECK constraint, so both tables are rebuilt
-- with the same columns, the same keys and indexes, and the widened provider
-- list; every row is copied unchanged. No column holds secret material.
CREATE TABLE account_limit_windows_al32 (
    org_id TEXT NOT NULL,
    account_id TEXT NOT NULL CHECK (length(account_id) >= 3),
    agent TEXT NOT NULL,
    limit_provider TEXT NOT NULL CHECK (limit_provider IN ('anthropic', 'anthropic-api',
        'openai-chatgpt', 'openai-api', 'google-code-assist', 'google-api', 'github-copilot',
        'cursor', 'xai', 'openrouter', 'deepseek', 'moonshot', 'zai', 'minimax', 'kimi-code',
        'qwen', 'unknown')),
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

INSERT INTO account_limit_windows_al32 (org_id, account_id, agent, limit_provider, window_kind, scope, label, used_percent, used,
    limit_value, unit, status, reset_at_ms, window_seconds, observed_at_ms, source,
    source_detail, device_id, observation_id, updated_at_ms)
SELECT org_id, account_id, agent, limit_provider, window_kind, scope, label, used_percent, used,
    limit_value, unit, status, reset_at_ms, window_seconds, observed_at_ms, source,
    source_detail, device_id, observation_id, updated_at_ms
FROM account_limit_windows;

DROP TABLE account_limit_windows;

ALTER TABLE account_limit_windows_al32 RENAME TO account_limit_windows;

CREATE INDEX idx_account_limit_windows_org_updated
    ON account_limit_windows (org_id, updated_at_ms);

CREATE TABLE account_limit_observations_al32 (
    org_id TEXT NOT NULL,
    observation_id TEXT NOT NULL CHECK (length(observation_id) = 26),
    account_id TEXT NOT NULL CHECK (length(account_id) >= 3),
    agent TEXT NOT NULL,
    limit_provider TEXT NOT NULL CHECK (limit_provider IN ('anthropic', 'anthropic-api',
        'openai-chatgpt', 'openai-api', 'google-code-assist', 'google-api', 'github-copilot',
        'cursor', 'xai', 'openrouter', 'deepseek', 'moonshot', 'zai', 'minimax', 'kimi-code',
        'qwen', 'unknown')),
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

INSERT INTO account_limit_observations_al32 (org_id, observation_id, account_id, agent, limit_provider, window_kind, scope, label,
    used_percent, used, limit_value, unit, status, reset_at_ms, window_seconds,
    observed_at_ms, observed_at_raw_ms, reset_basis, source, source_detail, device_id,
    local_seq, received_at_ms, future_skew)
SELECT org_id, observation_id, account_id, agent, limit_provider, window_kind, scope, label,
    used_percent, used, limit_value, unit, status, reset_at_ms, window_seconds,
    observed_at_ms, observed_at_raw_ms, reset_basis, source, source_detail, device_id,
    local_seq, received_at_ms, future_skew
FROM account_limit_observations;

DROP TABLE account_limit_observations;

ALTER TABLE account_limit_observations_al32 RENAME TO account_limit_observations;

CREATE INDEX idx_account_limit_observations_window
    ON account_limit_observations (org_id, account_id, window_kind, scope, observed_at_ms);
