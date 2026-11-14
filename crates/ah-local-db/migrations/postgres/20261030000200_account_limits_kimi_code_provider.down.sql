-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Back to the AL29 provider list; Kimi Code rows have no place in it.
DELETE FROM account_limit_windows WHERE limit_provider = 'kimi-code';

DELETE FROM account_limit_observations WHERE limit_provider = 'kimi-code';

ALTER TABLE account_limit_windows DROP CONSTRAINT account_limit_windows_limit_provider_check;

ALTER TABLE account_limit_windows ADD CONSTRAINT account_limit_windows_limit_provider_check
    CHECK (limit_provider IN (
    'anthropic', 'anthropic-api', 'openai-chatgpt', 'openai-api', 'google-code-assist', 'google-api',
    'github-copilot', 'cursor', 'xai', 'openrouter', 'deepseek', 'moonshot',
    'zai', 'minimax', 'qwen', 'unknown'));

ALTER TABLE account_limit_observations DROP CONSTRAINT account_limit_observations_limit_provider_check;

ALTER TABLE account_limit_observations ADD CONSTRAINT account_limit_observations_limit_provider_check
    CHECK (limit_provider IN (
    'anthropic', 'anthropic-api', 'openai-chatgpt', 'openai-api', 'google-code-assist', 'google-api',
    'github-copilot', 'cursor', 'xai', 'openrouter', 'deepseek', 'moonshot',
    'zai', 'minimax', 'qwen', 'unknown'));
