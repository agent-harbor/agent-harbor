/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { modelDisplayName } from '@agent-harbor/webui-shared/lib/model-display-name';

import { agentDisplayName } from '../agent-display-name';

describe('the agent rows sender name', () => {
  it('says a model the way people say it', () => {
    expect(modelDisplayName('claude-opus-4-7')).toBe('Opus 4.7');
    expect(modelDisplayName('claude-sonnet-4-5-20250929')).toBe('Sonnet 4.5');
    expect(modelDisplayName('gpt-5.1-codex')).toBe('GPT 5.1 Codex');
  });

  it('prefers the display name, then the model, then the agent', () => {
    expect(agentDisplayName({ type: 'claude-code', display_name: 'Alice' })).toBe('Alice');
    expect(agentDisplayName({ type: 'claude-code', settings: { model: 'claude-opus-4-7' } })).toBe(
      'Opus 4.7',
    );
    expect(agentDisplayName({ type: 'claude-code' })).toBe('Claude Code');
    expect(agentDisplayName(undefined)).toBeUndefined();
  });
});
