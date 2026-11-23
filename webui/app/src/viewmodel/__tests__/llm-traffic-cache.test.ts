/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The provider's prompt cache made visible (specs/LLM-Traffic-Visualizer.md
 * LTV-AREQ10): the split, the savings, the rates, and where the cached
 * prefix stops.
 */

import { describe, expect, it } from 'vitest';

import type {
  LlmTrafficExchangeDetail,
  LlmTrafficExchangeSummary,
} from '@agent-harbor/rest-client';

import {
  anthropicBreakpoints,
  cacheSavings,
  cacheSplit,
  cachedPrefix,
  formatRate,
  rebilledTokens,
} from '../llm-traffic-cache';

const summary = (extra: Partial<LlmTrafficExchangeSummary>): LlmTrafficExchangeSummary =>
  ({
    id: 'x',
    seq: 1,
    api: 'anthropic-messages',
    inference: true,
    ...extra,
  }) as LlmTrafficExchangeSummary;

const text = (chars: number) => ({ kind: 'text' as const, text: 'x'.repeat(chars) });

function detail(
  usage: NonNullable<LlmTrafficExchangeSummary['usage']>,
  api: LlmTrafficExchangeSummary['api'],
  body?: unknown,
): LlmTrafficExchangeDetail {
  return {
    summary: summary({ usage, api }),
    ...(body ? { request: { headers: [], body: JSON.stringify(body) } } : {}),
    conversation: {
      system: [text(400)],
      tools: [],
      messages: [0, 1, 2, 3].map(i => ({
        role: i % 2 ? 'assistant' : 'user',
        blocks: [text(400)],
      })),
      params: {},
    },
  } as LlmTrafficExchangeDetail;
}

describe('the prompt cache split', () => {
  it('splits an Anthropic prompt (input excludes the cache) and an OpenAI one (includes it)', () => {
    expect(
      cacheSplit(
        summary({ usage: { inputTokens: 10, cacheReadTokens: 80, cacheWriteTokens: 10 } }),
      ),
    ).toMatchObject({
      total: 100,
      read: { tokens: 80 },
      write: { tokens: 10 },
      uncached: { tokens: 10 },
    });
    expect(
      cacheSplit(
        summary({ api: 'openai-responses', usage: { inputTokens: 100, cacheReadTokens: 64 } }),
      ),
    ).toMatchObject({
      total: 100,
      read: { tokens: 64 },
      write: { tokens: 0 },
      uncached: { tokens: 36 },
    });
    expect(
      rebilledTokens(
        summary({ usage: { inputTokens: 10, cacheReadTokens: 80, cacheWriteTokens: 10 } }),
      ),
    ).toBe(20);
  });

  it('adds up what the cache saved over the priced exchanges', () => {
    const line = { tokens: 0, usdPerMtok: 0, usd: 0 };
    const breakdown = (without: number) => ({
      uncachedInput: line,
      cacheRead: line,
      cacheWrite: line,
      output: line,
      withoutCacheUsd: without,
    });
    expect(
      cacheSavings([
        summary({ costUsd: 0.1, costBreakdown: breakdown(0.4) }),
        summary({ costUsd: 0.2, costBreakdown: breakdown(0.25) }),
        summary({ costUsd: 0.5 }),
      ]),
    ).toEqual({
      cost: expect.closeTo(0.3),
      withoutCache: expect.closeTo(0.65),
      saved: expect.closeTo(0.35),
    });
  });

  it('formats rates per million tokens', () => {
    expect(formatRate(3)).toBe('$3.00/M');
    expect(formatRate(0.3)).toBe('$0.30/M');
    expect(formatRate(0.125)).toBe('$0.125/M');
    expect(formatRate(3.75)).toBe('$3.75/M');
  });
});

describe('where the cached prefix stops', () => {
  it('reads the Anthropic cache_control breakpoints', () => {
    const marked = { type: 'text', text: 'a', cache_control: { type: 'ephemeral' } };
    expect(
      anthropicBreakpoints(
        JSON.stringify({
          system: [marked],
          messages: [{ content: 'a' }, { content: [marked] }, { content: [{ type: 'text' }] }],
        }),
      ),
    ).toEqual([-1, 1]);
    expect(anthropicBreakpoints('{"messages":[]}')).toBeUndefined();
    expect(anthropicBreakpoints('not json cache_control')).toBeUndefined();
  });

  it('stops at the breakpoint whose prefix matches the cache read', () => {
    const marked = { type: 'text', text: 'a', cache_control: { type: 'ephemeral' } };
    const body = {
      system: [marked],
      messages: [{ content: 'a' }, { content: [marked] }, { content: 'a' }, { content: [marked] }],
    };
    // 5 equal parts of 200 tokens: the read of 600 is the system and two messages.
    const prefix = cachedPrefix(
      detail(
        { inputTokens: 10, cacheReadTokens: 600, cacheWriteTokens: 390 },
        'anthropic-messages',
        body,
      ),
    );
    expect(prefix).toEqual({ messages: 2, tokens: 600, written: 390, atBreakpoint: true });
  });

  it("estimates OpenAI's leading cached tokens from the messages' sizes", () => {
    const prefix = cachedPrefix(
      detail({ inputTokens: 1000, cacheReadTokens: 640 }, 'openai-responses'),
    );
    expect(prefix).toEqual({ messages: 2, tokens: 640, written: 0, atBreakpoint: false });
    expect(
      cachedPrefix(detail({ inputTokens: 1000, cacheReadTokens: 0 }, 'openai-responses')),
    ).toBeUndefined();
  });
});
