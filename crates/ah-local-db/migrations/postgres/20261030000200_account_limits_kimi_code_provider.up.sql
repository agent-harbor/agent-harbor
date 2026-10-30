-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The Kimi Code membership as a limit provider
-- (specs/Account-Limits-Dashboard.md, milestone AL32): widen both tables'
-- provider list with `kimi-code`, the spelling of
-- `LimitProvider::KimiCode`. It is Moonshot's coding-plan membership, a
-- separate product from `moonshot`, the pay-as-you-go Kimi API Platform.
-- Rows are untouched.
ALTER TABLE account_limit_windows DROP CONSTRAINT account_limit_windows_limit_provider_check;

ALTER TABLE account_limit_windows ADD CONSTRAINT account_limit_windows_limit_provider_check
    CHECK (limit_provider IN (
    'anthropic', 'anthropic-api', 'openai-chatgpt', 'openai-api', 'google-code-assist', 'google-api',
    'github-copilot', 'cursor', 'xai', 'openrouter', 'deepseek', 'moonshot',
    'zai', 'minimax', 'kimi-code', 'qwen', 'unknown'));

ALTER TABLE account_limit_observations DROP CONSTRAINT account_limit_observations_limit_provider_check;

ALTER TABLE account_limit_observations ADD CONSTRAINT account_limit_observations_limit_provider_check
    CHECK (limit_provider IN (
    'anthropic', 'anthropic-api', 'openai-chatgpt', 'openai-api', 'google-code-assist', 'google-api',
    'github-copilot', 'cursor', 'xai', 'openrouter', 'deepseek', 'moonshot',
    'zai', 'minimax', 'kimi-code', 'qwen', 'unknown'));
