/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Platform-Analytics PM2 — commercial Analytics view ViewModel tests.
 *
 * `test_commercial_analytics_views_store` (WebUI lowest layer): the commercial
 * analytics store/viewmodel derives the per-user token totals, the
 * per-subscription equivalent-cost report (with its per-model token table +
 * per-provider/global aggregates), the per-user activity breakdowns and the
 * average concurrent sessions per user from the injected platform payload. Pure
 * functions — no DOM/SolidJS. The Rust twins live in
 * `platform/crates/ah-platform-analytics/src/{cost,concurrency,lib}.rs`.
 */

import { describe, it, expect } from 'vitest';
import type { PlatformAnalyticsPayload } from '@agent-harbor/rest-client';
import {
  buildCommercialAnalyticsView,
  costMicrosForClass,
  providerOf,
  userTokenTotal,
  UNATTRIBUTED_ACCOUNT,
} from '@agent-harbor/webui-shared/viewmodel/commercial-analytics-view-vm';

// A representative commercial payload: two users, two subscriptions, a priced
// and an unpriced model, activity + concurrency per user.
const PAYLOAD: PlatformAnalyticsPayload = {
  perUserTokens: [
    { userId: 'u-alice', displayName: 'Alice', input: 1000, output: 400, cached: 100 },
    { userId: 'u-bob', input: 200, output: 50, cached: 0 },
  ],
  servedTokens: [
    // Anthropic subscription — priced model.
    { account: 'acct-anthropic', model: 'claude-opus', direction: 'input', tokens: 1_000_000 },
    { account: 'acct-anthropic', model: 'claude-opus', direction: 'output', tokens: 500_000 },
    { account: 'acct-anthropic', model: 'claude-opus', direction: 'cached', tokens: 200_000 },
    // OpenAI subscription — priced model.
    { account: 'acct-openai', model: 'gpt-4o', direction: 'input', tokens: 2_000_000 },
    { account: 'acct-openai', model: 'gpt-4o', direction: 'output', tokens: 1_000_000 },
    // Anthropic subscription — an UNPRICED model (absent from the rate table).
    {
      account: 'acct-anthropic',
      model: 'claude-experimental',
      direction: 'input',
      tokens: 300_000,
    },
    // Unattributed tokens (no serving account).
    { account: null, model: 'claude-opus', direction: 'input', tokens: 100_000 },
  ],
  rateTable: [
    // micro-USD per million tokens.
    {
      model: 'claude-opus',
      inputMicrosPerMtok: 15_000_000,
      outputMicrosPerMtok: 75_000_000,
      cachedMicrosPerMtok: 1_500_000,
    },
    { model: 'gpt-4o', inputMicrosPerMtok: 2_500_000, outputMicrosPerMtok: 10_000_000 },
  ],
  perUserActivity: [
    {
      userId: 'u-bob',
      avgNonIdleMs: 5000,
      avgTurnMs: 1200,
      avgIdleMs: 800,
      avgHumanResponseMs: 30000,
    },
    {
      userId: 'u-alice',
      displayName: 'Alice',
      avgNonIdleMs: 9000,
      avgTurnMs: 2000,
      avgIdleMs: 1500,
      avgHumanResponseMs: null,
    },
  ],
  perUserConcurrency: [
    { userId: 'u-alice', displayName: 'Alice', avgConcurrentSessions: 1.5 },
    { userId: 'u-bob', avgConcurrentSessions: 3.25 },
  ],
};

describe('test_commercial_analytics_views_store', () => {
  it('prices one token class against a per-million rate, rounding half-up', () => {
    // 1,000,000 tokens × 15,000,000 µ$/Mtok / 1e6 = 15,000,000 µ$ = $15.
    expect(costMicrosForClass(1_000_000, 15_000_000)).toBe(15_000_000);
    // Half-up rounding of a fractional micro-USD.
    expect(costMicrosForClass(1, 1_500_000)).toBe(2); // 1.5 → 2
    // An absent rate makes the class unpriced.
    expect(costMicrosForClass(1_000, null)).toBeNull();
    expect(costMicrosForClass(1_000, undefined)).toBeNull();
  });

  it('classifies models to providers like the Rust provider_of', () => {
    expect(providerOf('claude-opus')).toBe('anthropic');
    expect(providerOf('gpt-4o')).toBe('openai');
    expect(providerOf('gemini-2.0')).toBe('google');
    expect(providerOf('llama-3')).toBe('other');
  });

  it('derives per-user token totals scoped to a selected user', () => {
    const view = buildCommercialAnalyticsView(PAYLOAD);

    // Sorted by descending grand total.
    expect(view.perUserTokens.map(u => u.userId)).toEqual(['u-alice', 'u-bob']);
    const alice = userTokenTotal(view, 'u-alice');
    expect(alice).toEqual({
      userId: 'u-alice',
      displayName: 'Alice',
      input: 1000,
      output: 400,
      cached: 100,
      total: 1500,
    });
    // Bob has no display name → falls back to the id.
    expect(userTokenTotal(view, 'u-bob')!.displayName).toBe('u-bob');
    expect(userTokenTotal(view, 'u-bob')!.total).toBe(250);
    expect(userTokenTotal(view, 'u-missing')).toBeUndefined();
  });

  it('derives the equivalent cost per subscription with its per-model token table', () => {
    const view = buildCommercialAnalyticsView(PAYLOAD).equivalentCost;

    // Subscriptions sorted by account; the unattributed bucket uses the sentinel.
    expect(view.perSubscription.map(s => s.account)).toEqual([
      UNATTRIBUTED_ACCOUNT,
      'acct-anthropic',
      'acct-openai',
    ]);

    const anthropic = view.perSubscription.find(s => s.account === 'acct-anthropic')!;
    const opus = anthropic.models.find(m => m.model === 'claude-opus')!;
    // Per-model token table is RETAINED alongside the cost.
    expect(opus.tokens).toEqual({
      input: 1_000_000,
      output: 500_000,
      cached: 200_000,
      total: 1_700_000,
    });
    // Cost = 1M×15 + 0.5M×75 + 0.2M×1.5 (µ$/Mtok) = 15M + 37.5M + 0.3M = 52.8M µ$.
    expect(opus.costMicrosUsd).toBe(15_000_000 + 37_500_000 + 300_000);

    // The unpriced model is reported tokens-only (cost null), not guessed.
    const experimental = anthropic.models.find(m => m.model === 'claude-experimental')!;
    expect(experimental.tokens.input).toBe(300_000);
    expect(experimental.costMicrosUsd).toBeNull();
    expect(view.unpriced).toContainEqual({
      account: 'acct-anthropic',
      model: 'claude-experimental',
    });

    // Subscription total only sums priced models.
    expect(anthropic.totalCostMicrosUsd).toBe(52_800_000);

    // OpenAI: 2M×2.5 + 1M×10 = 5M + 10M = 15M µ$.
    const openai = view.perSubscription.find(s => s.account === 'acct-openai')!;
    expect(openai.totalCostMicrosUsd).toBe(15_000_000);

    // Unattributed opus input: 0.1M × 15 = 1.5M µ$.
    const unattributed = view.perSubscription.find(s => s.account === UNATTRIBUTED_ACCOUNT)!;
    expect(unattributed.totalCostMicrosUsd).toBe(1_500_000);

    // Per-provider aggregate: anthropic = 52.8M (opus) + 1.5M (unattributed opus).
    const byProvider = Object.fromEntries(
      view.perProviderCostMicrosUsd.map(p => [p.label, p.micros]),
    );
    expect(byProvider['anthropic']).toBe(52_800_000 + 1_500_000);
    expect(byProvider['openai']).toBe(15_000_000);

    // Global cost = sum of every priced model's cost across subscriptions.
    expect(view.globalCostMicrosUsd).toBe(52_800_000 + 15_000_000 + 1_500_000);
    // Global tokens count priced AND unpriced tokens.
    expect(view.globalTokens).toBe(1_700_000 + 3_000_000 + 300_000 + 100_000);
  });

  it('derives per-user activity breakdowns and average concurrent sessions', () => {
    const view = buildCommercialAnalyticsView(PAYLOAD);

    // Activity sorted by user id, display name falling back to id.
    expect(view.perUserActivity.map(a => a.userId)).toEqual(['u-alice', 'u-bob']);
    const bob = view.perUserActivity.find(a => a.userId === 'u-bob')!;
    expect(bob.displayName).toBe('u-bob');
    expect(bob.avgNonIdleMs).toBe(5000);
    expect(bob.avgHumanResponseMs).toBe(30000);
    // A user with no feedback responses reports null (unmeasured), not zero.
    const alice = view.perUserActivity.find(a => a.userId === 'u-alice')!;
    expect(alice.avgHumanResponseMs).toBeNull();

    // Concurrency sorted by descending average.
    expect(view.perUserConcurrency.map(c => c.userId)).toEqual(['u-bob', 'u-alice']);
    expect(view.perUserConcurrency[0]!.avgConcurrentSessions).toBe(3.25);
  });

  it('handles an empty payload without throwing', () => {
    const view = buildCommercialAnalyticsView({
      perUserTokens: [],
      servedTokens: [],
      rateTable: [],
      perUserActivity: [],
      perUserConcurrency: [],
    });
    expect(view.perUserTokens).toEqual([]);
    expect(view.equivalentCost.perSubscription).toEqual([]);
    expect(view.equivalentCost.globalCostMicrosUsd).toBe(0);
    expect(view.equivalentCost.globalTokens).toBe(0);
  });
});
