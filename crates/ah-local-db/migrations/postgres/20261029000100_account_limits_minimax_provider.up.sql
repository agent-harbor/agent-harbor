-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- MiniMax as a limit provider (specs/Account-Limits-Dashboard.md, milestone
-- AL29): widen both tables' provider list with `minimax`, the spelling of
-- `LimitProvider::Minimax`. Rows are untouched.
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
