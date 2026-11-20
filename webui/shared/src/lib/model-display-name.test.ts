// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { describe, expect, it } from 'vitest';

import { canonicalModelId, modelDisplayName, modelLabel } from './model-display-name.js';

describe('modelDisplayName (assets/model-names.json)', () => {
  it.each([
    // Claude: the family and its version, either naming order.
    ['claude-opus-4-7', 'Opus 4.7'],
    ['claude-sonnet-4-5', 'Sonnet 4.5'],
    ['claude-sonnet-4-5-20250929', 'Sonnet 4.5'],
    ['claude-haiku-4-5-20251001', 'Haiku 4.5'],
    ['claude-opus-4-20250514', 'Opus 4'],
    ['claude-opus-4-1', 'Opus 4.1'],
    ['claude-3-5-sonnet-20241022', 'Sonnet 3.5'],
    ['claude-3-opus-20240229', 'Opus 3'],
    ['claude-3-5-sonnet-latest', 'Sonnet 3.5'],
    // Provider prefixes and cloud wrappers are dropped.
    ['anthropic/claude-sonnet-4-5', 'Sonnet 4.5'],
    ['us.anthropic.claude-sonnet-4-5-20250929-v1:0', 'Sonnet 4.5'],
    ['claude-3-5-sonnet@20240620', 'Sonnet 3.5'],
    ['openai/gpt-5.1-codex', 'GPT 5.1 Codex'],
    // GPT, the o-series and the exceptions.
    ['gpt-5.1-codex', 'GPT 5.1 Codex'],
    ['gpt-5.1-codex-max', 'GPT 5.1 Codex Max'],
    ['gpt-5', 'GPT 5'],
    ['gpt-5-mini', 'GPT 5 mini'],
    ['gpt-4.1', 'GPT 4.1'],
    ['gpt-4o', 'GPT-4o'],
    ['gpt-4o-2024-08-06', 'GPT-4o'],
    ['gpt-4o-mini', 'GPT-4o mini'],
    ['o3', 'o3'],
    ['o4-mini', 'o4-mini'],
    // Other families.
    ['gemini-2.5-pro', 'Gemini 2.5 Pro'],
    ['google/gemini-3-pro', 'Gemini 3 Pro'],
    ['grok-4', 'Grok 4'],
    ['grok-code-fast-1', 'Grok Code Fast 1'],
    ['deepseek-chat', 'DeepSeek V3'],
    ['deepseek-v3.1', 'DeepSeek V3.1'],
    ['qwen3-coder-plus', 'Qwen3 Coder Plus'],
    ['llama-3.1-70b', 'Llama 3.1 70B'],
    ['kimi-k2', 'Kimi K2'],
    ['glm-4.6', 'GLM 4.6'],
    // An id no rule knows is cased word by word.
    ['muse-scenario-model', 'Muse Scenario Model'],
  ])('%s → %s', (id, name) => {
    expect(modelDisplayName(id)).toBe(name);
  });

  it('is case-insensitive and trims', () => {
    expect(modelDisplayName('  Claude-Opus-4-7 ')).toBe('Opus 4.7');
  });

  it('has no name for no model', () => {
    for (const id of ['', '   ', 'unknown', 'default', null, undefined]) {
      expect(modelDisplayName(id)).toBe('');
    }
  });

  it('drops the provider prefix and the date suffix from the id', () => {
    expect(canonicalModelId('anthropic/claude-sonnet-4-5-20250929')).toBe('claude-sonnet-4-5');
    expect(canonicalModelId('openai/gpt-4o-2024-08-06')).toBe('gpt-4o');
  });

  it('labels with the id when there is no name', () => {
    expect(modelLabel('claude-opus-4-7')).toBe('Opus 4.7');
    expect(modelLabel('unknown')).toBe('unknown');
    expect(modelLabel(undefined)).toBe('');
  });
});
