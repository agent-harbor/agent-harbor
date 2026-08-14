/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Provider-result selection and the shape of the request the loops put on the
 * wire. Carries over the coverage of the Rust `first_successful_result` tests
 * and of the flag translation that preceded the REST ask endpoint.
 */

import { beforeEach, describe, expect, it, vi } from 'vitest';

const { askSpy } = vi.hoisted(() => ({ askSpy: vi.fn() }));
vi.mock('@agent-harbor/sdk', () => ({ sdk: { ask: askSpy } }));

const { ask, askOptionsFromFlags, firstSuccessful } = await import('../loops/ask.js');
type ProviderResult = import('../loops/ask.js').ProviderResult;

function result(overrides: Partial<ProviderResult>): ProviderResult {
  return { provider: 'p', content: 'answer', ...overrides };
}

beforeEach(() => {
  askSpy.mockReset();
  askSpy.mockResolvedValue({ results: [result({})], asksSpent: 1, askLimit: 2000 });
});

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

describe('ask', () => {
  /** The single request the loop put on the wire for one `ask` call. */
  async function requestFor(options: Parameters<typeof ask>[1]): Promise<Record<string, unknown>> {
    askSpy.mockClear();
    await ask('the question', options);
    // One ask is one request: the loop must not retry or fan out on its own,
    // because provider redundancy is the endpoint's job.
    expect(askSpy).toHaveBeenCalledTimes(1);
    return askSpy.mock.calls[0][0] as Record<string, unknown>;
  }

  it('posts the prompt in the body, not in argv', async () => {
    // Generation prompts carry whole feature catalogs and spec suites; every
    // platform has an argv limit a real catalog exceeds.
    const huge = 'x'.repeat(500_000);
    await ask(huge);
    expect((askSpy.mock.calls[0][0] as { prompt: string }).prompt).toBe(huge);
  });

  it('translates provider selection', async () => {
    expect(await requestFor({ all: true, withAgents: true })).toMatchObject({
      all: true,
      withAgents: true,
    });
    expect(await requestFor({ include: ['chatgpt', 'gemini'] })).toMatchObject({
      include: ['chatgpt', 'gemini'],
    });
    expect(await requestFor({ service: 'gemini', model: 'pro' })).toMatchObject({
      service: 'gemini',
      model: 'pro',
    });
  });

  it('translates the thinking modality', async () => {
    expect(await requestFor({ modality: 'instant' })).toMatchObject({ modality: 'instant' });
    expect(await requestFor({ modality: 'deep-think' })).toMatchObject({ modality: 'deep-think' });
    expect(await requestFor({ modality: 'deep-research' })).toMatchObject({
      modality: 'deep-research',
    });
    // Absent means "server default", which is the deepest pass.
    expect(await requestFor({})).not.toHaveProperty('modality');
  });

  it('passes incognito through, which review isolation depends on', async () => {
    expect(await requestFor({ incognito: true })).toMatchObject({ incognito: true });
  });

  it('omits an empty selection rather than filtering to nothing', async () => {
    // `include: []` must mean "no restriction". Sending it verbatim would ask
    // the server to retain only providers in an empty list — every campaign
    // would then fail with "no provider answered".
    const request = await requestFor({ include: [], exclude: [] });
    expect(request).not.toHaveProperty('include');
    expect(request).not.toHaveProperty('exclude');
  });

  it('returns the provider records untouched', async () => {
    askSpy.mockResolvedValue({
      results: [result({ provider: 'chatgpt', content: 'hi' })],
      asksSpent: 3,
      askLimit: 2000,
    });
    expect(await ask('q')).toEqual([{ provider: 'chatgpt', content: 'hi' }]);
  });

  // The architectural invariant this whole endpoint exists to enforce: the
  // TypeScript names providers and a modality, and nothing else. If a
  // credential-shaped field ever appears in this request, credentials have
  // crossed back over the SDK boundary.
  it('never puts a credential on the wire', async () => {
    const request = await requestFor({
      all: true,
      withAgents: true,
      allowLogin: true,
      browserProfile: 'default',
      service: 'chatgpt',
      model: 'o3',
    });
    const forbidden = /token|secret|key|password|credential|cookie|authorization|bearer/i;
    for (const field of Object.keys(request)) {
      expect(field, `${field} looks like a credential`).not.toMatch(forbidden);
    }
    // A profile NAME is a selector, not a secret — the server resolves it to
    // an authenticated profile on its own side.
    expect(request['browserProfile']).toBe('default');
  });
});

describe('askOptionsFromFlags', () => {
  const flags = (values: Record<string, string | boolean | string[]>) =>
    askOptionsFromFlags(
      (name, fallback) => (typeof values[name] === 'string' ? (values[name] as string) : fallback),
      name => (typeof values[name] === 'string' ? (values[name] as string) : undefined),
      name => values[name] === true,
      name => (Array.isArray(values[name]) ? (values[name] as string[]) : []),
    );

  it('defaults to the deepest pass, which is the review default', () => {
    expect(flags({}).modality).toBe('deep-research');
  });

  it('honours an explicit modality flag', () => {
    expect(flags({ instant: true }).modality).toBe('instant');
    expect(flags({ 'deep-think': true }).modality).toBe('deep-think');
  });

  it('reads provider selection and timeout', () => {
    const options = flags({
      'only-agents': true,
      include: ['claude'],
      timeout: '900',
      service: 'gemini',
    });
    expect(options.onlyAgents).toBe(true);
    expect(options.include).toEqual(['claude']);
    expect(options.timeoutSeconds).toBe(900);
    expect(options.service).toBe('gemini');
  });
});
