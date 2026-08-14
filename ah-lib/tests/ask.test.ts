/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Provider-result selection and `ah ask` flag translation. Carries over the
 * coverage of the Rust `first_successful_result` tests.
 */

import { describe, expect, it } from 'vitest';
import { askFlags, firstSuccessful, type ProviderResult } from '../loops/ask.js';

function result(overrides: Partial<ProviderResult>): ProviderResult {
  return { provider: 'p', content: 'answer', ...overrides };
}

describe('firstSuccessful', () => {
  it('takes the first result that carries content', () => {
    const picked = firstSuccessful(
      [result({ provider: 'a', content: 'first' }), result({ provider: 'b', content: 'second' })],
      'a plan',
    );
    expect(picked.provider).toBe('a');
  });

  it('skips a result that errored', () => {
    const picked = firstSuccessful(
      [
        result({ provider: 'a', content: '', error: 'timed out' }),
        result({ provider: 'b', content: 'second' }),
      ],
      'a plan',
    );
    expect(picked.provider).toBe('b');
  });

  it('skips an empty answer even when no error was reported', () => {
    // A provider that returns nothing has not answered, whatever it claims.
    const picked = firstSuccessful(
      [result({ provider: 'a', content: '   ' }), result({ provider: 'b', content: 'real' })],
      'a plan',
    );
    expect(picked.provider).toBe('b');
  });

  it('names every provider and its reason when all of them failed', () => {
    expect(() =>
      firstSuccessful(
        [
          result({ provider: 'chatgpt', content: '', error: 'quota exceeded' }),
          result({ provider: 'gemini', content: '' }),
        ],
        'a plan',
      ),
    ).toThrow(/chatgpt: quota exceeded[\s\S]*gemini: empty response/);
  });

  it('explains how to configure a provider when none were available', () => {
    expect(() => firstSuccessful([], 'a plan')).toThrow(/browser-profiles create|--only-agents/);
  });
});

describe('askFlags', () => {
  it('translates provider selection', () => {
    expect(askFlags({ all: true, withAgents: true })).toEqual(['--all', '--with-agents']);
    expect(askFlags({ include: ['chatgpt', 'gemini'] })).toEqual(['--include=chatgpt,gemini']);
    expect(askFlags({ service: 'gemini', model: 'pro' })).toEqual([
      '--service=gemini',
      '--model=pro',
    ]);
  });

  it('translates the thinking modality', () => {
    expect(askFlags({ modality: 'instant' })).toEqual(['--instant']);
    expect(askFlags({ modality: 'deep-think' })).toEqual(['--deep-think']);
    expect(askFlags({ modality: 'deep-research' })).toEqual(['--deep-research']);
    expect(askFlags({})).toEqual([]);
  });

  it('passes incognito through, which review isolation depends on', () => {
    expect(askFlags({ incognito: true })).toContain('--incognito');
  });

  it('emits nothing for an empty selection', () => {
    expect(askFlags({ include: [], exclude: [] })).toEqual([]);
  });
});
