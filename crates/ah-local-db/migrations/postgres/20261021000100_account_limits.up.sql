-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Account limits dashboard storage. The PostgreSQL half of the SQLite
-- migration of the same version; see that file for the model
-- (specs/Account-Limits-Dashboard.md § Data model; milestone AL1).
-- `used_percent`, `used` and `limit_value` are `double precision`, the type
-- the SQLite REAL values decode to through the `Any` driver; flags and
-- counters are `bigint` for the same reason.
--
-- Hosted posture: no hosted serving path reads or writes these tables; the
-- stores run in the local daemon and on the open server. `ah-migrate`
-- converges them to the forced tenant floor with no serving authority
-- (`UNSERVED_TENANT_TABLES`; specs/Hosted-Tenant-Isolation.md).

CREATE TABLE account_limit_windows (
    org_id         text NOT NULL,
    account_id     text NOT NULL,
    agent          text NOT NULL,
    limit_provider text NOT NULL,
    window_kind    text NOT NULL,
    scope          text NOT NULL DEFAULT '',
    label          text,
    used_percent   double precision,
    used           double precision,
    limit_value    double precision,
    unit           text,
    status         text NOT NULL,
    reset_at_ms    bigint,
    window_seconds bigint,
    observed_at_ms bigint NOT NULL,
    source         text NOT NULL,
    source_detail  text,
    device_id      text NOT NULL,
    observation_id text NOT NULL,
    updated_at_ms  bigint NOT NULL,
    CONSTRAINT account_limit_windows_pkey PRIMARY KEY (org_id, account_id, window_kind, scope),
    CONSTRAINT account_limit_windows_account_id_check CHECK (length(account_id) >= 3),
    CONSTRAINT account_limit_windows_limit_provider_check CHECK (limit_provider IN ('anthropic',
        'anthropic-api', 'openai-chatgpt', 'openai-api', 'google-code-assist', 'google-api',
        'github-copilot', 'cursor', 'xai', 'openrouter', 'deepseek', 'moonshot', 'zai', 'qwen',
        'unknown')),
    CONSTRAINT account_limit_windows_window_kind_check CHECK (window_kind IN ('rolling_5h',
        'weekly', 'daily', 'monthly', 'per_minute', 'credits', 'overage', 'other')),
    CONSTRAINT account_limit_windows_used_percent_check
        CHECK (used_percent IS NULL OR used_percent >= 0),
    CONSTRAINT account_limit_windows_status_check
        CHECK (status IN ('ok', 'warning', 'limited', 'unknown')),
    CONSTRAINT account_limit_windows_window_seconds_check
        CHECK (window_seconds IS NULL OR window_seconds > 0),
    CONSTRAINT account_limit_windows_source_check CHECK (source IN ('proxy_header',
        'proxy_body', 'provider_api', 'browser_page', 'agent_output', 'legacy_accounts_toml')),
    CONSTRAINT account_limit_windows_device_id_check CHECK (length(device_id) >= 1),
    CONSTRAINT account_limit_windows_observation_id_check CHECK (length(observation_id) = 26)
);

CREATE INDEX idx_account_limit_windows_org_updated
    ON account_limit_windows USING btree (org_id, updated_at_ms);

CREATE TABLE account_limit_observations (
    org_id             text NOT NULL,
    observation_id     text NOT NULL,
    account_id         text NOT NULL,
    agent              text NOT NULL,
    limit_provider     text NOT NULL,
    window_kind        text NOT NULL,
    scope              text NOT NULL DEFAULT '',
    label              text,
    used_percent       double precision,
    used               double precision,
    limit_value        double precision,
    unit               text,
    status             text NOT NULL,
    reset_at_ms        bigint,
    window_seconds     bigint,
    observed_at_ms     bigint NOT NULL,
    observed_at_raw_ms bigint NOT NULL,
    reset_basis        text NOT NULL,
    source             text NOT NULL,
    source_detail      text,
    device_id          text NOT NULL,
    local_seq          bigint NOT NULL,
    received_at_ms     bigint NOT NULL,
    future_skew        bigint NOT NULL DEFAULT 0,
    CONSTRAINT account_limit_observations_pkey PRIMARY KEY (org_id, observation_id),
    CONSTRAINT account_limit_observations_device_seq_key UNIQUE (org_id, device_id, local_seq),
    CONSTRAINT account_limit_observations_observation_id_check
        CHECK (length(observation_id) = 26),
    CONSTRAINT account_limit_observations_account_id_check CHECK (length(account_id) >= 3),
    CONSTRAINT account_limit_observations_limit_provider_check CHECK (limit_provider IN (
        'anthropic', 'anthropic-api', 'openai-chatgpt', 'openai-api', 'google-code-assist',
        'google-api', 'github-copilot', 'cursor', 'xai', 'openrouter', 'deepseek', 'moonshot',
        'zai', 'qwen', 'unknown')),
    CONSTRAINT account_limit_observations_window_kind_check CHECK (window_kind IN ('rolling_5h',
        'weekly', 'daily', 'monthly', 'per_minute', 'credits', 'overage', 'other')),
    CONSTRAINT account_limit_observations_used_percent_check
        CHECK (used_percent IS NULL OR used_percent >= 0),
    CONSTRAINT account_limit_observations_status_check
        CHECK (status IN ('ok', 'warning', 'limited', 'unknown')),
    CONSTRAINT account_limit_observations_window_seconds_check
        CHECK (window_seconds IS NULL OR window_seconds > 0),
    CONSTRAINT account_limit_observations_reset_basis_check
        CHECK (reset_basis IN ('absolute', 'relative')),
    CONSTRAINT account_limit_observations_source_check CHECK (source IN ('proxy_header',
        'proxy_body', 'provider_api', 'browser_page', 'agent_output', 'legacy_accounts_toml')),
    CONSTRAINT account_limit_observations_device_id_check CHECK (length(device_id) >= 1),
    CONSTRAINT account_limit_observations_local_seq_check CHECK (local_seq >= 1),
    CONSTRAINT account_limit_observations_future_skew_check CHECK (future_skew IN (0, 1))
);

CREATE INDEX idx_account_limit_observations_window
    ON account_limit_observations USING btree
    (org_id, account_id, window_kind, scope, observed_at_ms);

CREATE TABLE account_credential_facts (
    org_id                     text NOT NULL,
    account_id                 text NOT NULL,
    device_id                  text NOT NULL,
    signed_in                  text NOT NULL,
    credential_kind            text,
    access_expires_at_ms       bigint,
    refresh_expires_at_ms      bigint,
    issued_token_expires_at_ms bigint,
    session_expires_at_ms      bigint,
    plan_tier                  text,
    last_verified_at_ms        bigint,
    last_verify_result         text,
    refresh_urgency            text,
    factors_json               text NOT NULL DEFAULT '[]',
    observed_at_ms             bigint NOT NULL,
    source                     text NOT NULL,
    observation_id             text NOT NULL,
    updated_at_ms              bigint NOT NULL,
    CONSTRAINT account_credential_facts_pkey PRIMARY KEY (org_id, account_id, device_id),
    CONSTRAINT account_credential_facts_account_id_check CHECK (length(account_id) >= 3),
    CONSTRAINT account_credential_facts_device_id_check CHECK (length(device_id) >= 1),
    CONSTRAINT account_credential_facts_signed_in_check
        CHECK (signed_in IN ('signed_in', 'signed_out', 'invalid', 'unknown')),
    CONSTRAINT account_credential_facts_credential_kind_check CHECK (credential_kind IS NULL
        OR credential_kind IN ('static-key', 'long-lived-issued-token', 'rotating-token',
        'browser-session')),
    CONSTRAINT account_credential_facts_last_verify_result_check CHECK (last_verify_result IS NULL
        OR last_verify_result IN ('success', 'expired', 'invalid', 'error', 'skipped')),
    CONSTRAINT account_credential_facts_refresh_urgency_check CHECK (refresh_urgency IS NULL
        OR refresh_urgency IN ('none', 'rotation-due', 'expiry-re-login',
        'reactive-invalidation')),
    CONSTRAINT account_credential_facts_source_check CHECK (source IN ('proxy_header',
        'proxy_body', 'provider_api', 'browser_page', 'agent_output', 'legacy_accounts_toml')),
    CONSTRAINT account_credential_facts_observation_id_check CHECK (length(observation_id) = 26)
);

CREATE TABLE account_limit_collector_state (
    org_id               text NOT NULL,
    account_id           text NOT NULL,
    collector            text NOT NULL,
    next_due_at_ms       bigint,
    last_attempt_at_ms   bigint,
    last_success_at_ms   bigint,
    consecutive_failures bigint NOT NULL DEFAULT 0,
    backoff_until_ms     bigint,
    last_outcome         text,
    last_error_code      text,
    updated_at_ms        bigint NOT NULL,
    CONSTRAINT account_limit_collector_state_pkey PRIMARY KEY (org_id, account_id, collector),
    CONSTRAINT account_limit_collector_state_account_id_check CHECK (length(account_id) >= 3),
    CONSTRAINT account_limit_collector_state_collector_check CHECK (length(collector) >= 1),
    CONSTRAINT account_limit_collector_state_failures_check CHECK (consecutive_failures >= 0),
    CONSTRAINT account_limit_collector_state_last_outcome_check CHECK (last_outcome IS NULL
        OR last_outcome IN ('ok', 'signed_out', 'invalid', 'throttled', 'drift', 'unsupported',
        'error'))
);

CREATE INDEX idx_account_limit_collector_state_due
    ON account_limit_collector_state USING btree (org_id, next_due_at_ms);

CREATE TABLE account_limit_sync_cursors (
    org_id               text NOT NULL,
    server_id            text NOT NULL,
    last_acked_local_seq bigint NOT NULL DEFAULT 0,
    last_pulled_cursor   text,
    clock_skew_ms        bigint NOT NULL DEFAULT 0,
    last_contact_at_ms   bigint,
    updated_at_ms        bigint NOT NULL,
    CONSTRAINT account_limit_sync_cursors_pkey PRIMARY KEY (org_id, server_id),
    CONSTRAINT account_limit_sync_cursors_server_id_check CHECK (length(server_id) >= 1),
    CONSTRAINT account_limit_sync_cursors_acked_check CHECK (last_acked_local_seq >= 0)
);

CREATE TABLE account_limit_sync_devices (
    org_id                  text NOT NULL,
    device_id               text NOT NULL,
    last_ingested_local_seq bigint NOT NULL DEFAULT 0,
    clock_skew_ms           bigint NOT NULL DEFAULT 0,
    last_seen_at_ms         bigint,
    updated_at_ms           bigint NOT NULL,
    CONSTRAINT account_limit_sync_devices_pkey PRIMARY KEY (org_id, device_id),
    CONSTRAINT account_limit_sync_devices_device_id_check CHECK (length(device_id) >= 1),
    CONSTRAINT account_limit_sync_devices_ingested_check CHECK (last_ingested_local_seq >= 0)
);
