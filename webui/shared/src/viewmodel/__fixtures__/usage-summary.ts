/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `SessionUsageSummary` of the status-row plan's replayed session, as
 * literals: the same numbers the Rust tests assert for the same usage records
 * (`crates/ah-rest-server/tests/usage_summary_fixture/mod.rs`, `EXPECTED_*`, and
 * `crates/ah-tui/tests/cost_meter.rs`, `the_figures_equal_the_rest_servers_literals`):
 * eight requests, a total of 608,200 micro-dollars, a spending rate of 2,494,800
 * micro-dollars an hour, 3% of a 1,000,000-token window on req_08 and one
 * compaction (1% before, 3% after). They were computed outside any code under
 * test, from the price table's rows and the records' token fields.
 *
 * Shared by the view-model unit test and the Playwright spec, so the browser is
 * tested against the figures the server and the TUI are tested against. The
 * fixture is typed with the client's own `SessionUsageSummary`, which a test
 * keeps equal to the contract, so a change of the wire shape fails to compile.
 */

import type { SessionUsageSummary } from '@agent-harbor/rest-client';

/** The replayed session's id in the fixtures. */
export const USAGE_FIXTURE_SESSION_ID = 'ses-usage-fixture';

/** The figures the Rust tests assert (`EXPECTED_*`), micro-dollars unless named. */
export const EXPECTED = {
  totalMicroUsd: 608_200,
  mainMicroUsd: 475_800,
  subagentMicroUsd: 48_500,
  compactionMicroUsd: 83_200,
  auxiliaryMicroUsd: 700,
  opusMicroUsd: 559_000,
  haikuMicroUsd: 700,
  byKindMicroUsd: [22_600, 12_000, 287_500, 96_000, 190_100],
  rateMicroUsdPerHour: 2_494_800,
  contextTokens: 33_400,
  contextPercent: 3,
  windowTokens: 1_000_000,
  compactionBeforePercent: 1,
  compactionAfterPercent: 3,
} as const;

/** The price table's version (`crates/ah-llm-cost/data/price-table.toml`). */
export const PRICE_TABLE_VERSION = '2026-11-10.1';

/**
 * The summary of the replayed API-key session: the real figure is the
 * API-equivalent one and exact (no `~`).
 */
export function replayedSessionSummary(
  overrides: Partial<SessionUsageSummary> = {},
): SessionUsageSummary {
  return {
    sessionId: USAGE_FIXTURE_SESSION_ID,
    asOfMs: 1_794_312_000_000,
    usageSource: true,
    requests: 8,
    partial: false,
    estimated: false,
    unpricedRequests: 0,
    priceTableVersion: PRICE_TABLE_VERSION,
    cost: {
      apiEquivalentMicroUsd: EXPECTED.totalMicroUsd,
      realMicroUsd: EXPECTED.totalMicroUsd,
      realApproximate: false,
      requestsWithoutReal: 0,
      providerReportedMicroUsd: 0,
      byModel: [
        {
          key: 'claude-haiku-4-5',
          apiEquivalentMicroUsd: EXPECTED.haikuMicroUsd,
          realMicroUsd: EXPECTED.haikuMicroUsd,
          requests: 1,
        },
        {
          key: 'claude-opus-5-5',
          apiEquivalentMicroUsd: EXPECTED.opusMicroUsd,
          realMicroUsd: EXPECTED.opusMicroUsd,
          requests: 6,
        },
        {
          key: 'claude-sonnet-5-5',
          apiEquivalentMicroUsd: EXPECTED.subagentMicroUsd,
          realMicroUsd: EXPECTED.subagentMicroUsd,
          requests: 1,
        },
      ],
      byRole: [
        {
          key: 'auxiliary',
          apiEquivalentMicroUsd: EXPECTED.auxiliaryMicroUsd,
          realMicroUsd: EXPECTED.auxiliaryMicroUsd,
          requests: 1,
        },
        {
          key: 'compaction',
          apiEquivalentMicroUsd: EXPECTED.compactionMicroUsd,
          realMicroUsd: EXPECTED.compactionMicroUsd,
          requests: 1,
        },
        {
          key: 'main',
          apiEquivalentMicroUsd: EXPECTED.mainMicroUsd,
          realMicroUsd: EXPECTED.mainMicroUsd,
          requests: 5,
        },
        {
          key: 'subagent',
          apiEquivalentMicroUsd: EXPECTED.subagentMicroUsd,
          realMicroUsd: EXPECTED.subagentMicroUsd,
          requests: 1,
        },
      ],
      byAccount: [
        {
          key: 'work-api',
          apiEquivalentMicroUsd: EXPECTED.totalMicroUsd,
          realMicroUsd: EXPECTED.totalMicroUsd,
          requests: 8,
        },
      ],
      byKind: {
        uncachedInput: EXPECTED.byKindMicroUsd[0],
        cacheRead: EXPECTED.byKindMicroUsd[1],
        cacheWrite5m: EXPECTED.byKindMicroUsd[2],
        cacheWrite1h: EXPECTED.byKindMicroUsd[3],
        cacheWriteDefault: 0,
        output: EXPECTED.byKindMicroUsd[4],
        webSearch: 0,
      },
      byBasis: { apiKey: 8, planWithoutEstimate: 0, unknown: 0 },
    },
    rate: {
      windowMinutes: 5,
      apiEquivalentMicroUsdPerHour: EXPECTED.rateMicroUsdPerHour,
      realMicroUsdPerHour: EXPECTED.rateMicroUsdPerHour,
      // One bucket per minute, each request's cost times 60 in the minute it
      // completed (req_01 to req_08: 112,800; 48,500; 50,200; 105,600; 83,200;
      // 700; 168,000; 39,200 micro-dollars), so the buckets add up to the total.
      history: {
        apiEquivalentMicroUsdPerHour: [
          0, 6_768_000, 2_910_000, 3_012_000, 6_336_000, 4_992_000, 42_000, 10_080_000, 2_352_000,
          0, 0,
        ],
        realMicroUsdPerHour: [
          0, 6_768_000, 2_910_000, 3_012_000, 6_336_000, 4_992_000, 42_000, 10_080_000, 2_352_000,
          0, 0,
        ],
      },
    },
    context: {
      requestId: 'req_08',
      model: 'claude-opus-5-5',
      percent: EXPECTED.contextPercent,
      tokens: EXPECTED.contextTokens,
      window: { tokens: EXPECTED.windowTokens, source: 'catalog' },
      estimated: false,
      uncachedInputTokens: 300,
      cacheReadTokens: 30_000,
      cacheWrite5mTokens: 2_000,
      cacheWrite1hTokens: 0,
      cacheWriteDefaultTokens: 0,
      outputTokens: 1_100,
      // Of the 33,400 occupied tokens (`EXPECTED.contextTokens`), each part's whole percent.
      cacheReadPercent: 90,
      cacheWritePercent: 6,
      uncachedInputPercent: 1,
      outputPercent: 3,
      compactions: [
        {
          requestId: 'req_05',
          completedAtMs: 1_794_311_640_000,
          beforePercent: EXPECTED.compactionBeforePercent,
          afterPercent: EXPECTED.compactionAfterPercent,
        },
      ],
    },
    ...overrides,
  };
}

/**
 * The same session once the account's plan cost is estimated for part of it: two
 * requests on a plan with an estimate (their share of the plan price), two on a
 * plan without one yet (the `~` mark) and four on an API key, so the real figure
 * differs from the API-equivalent one and carries the `~` mark. The real figures
 * here are invented (412,300 micro-dollars and 1,800,000 an hour): no Rust
 * fixture has a plan-cost estimate yet, and the two chips need distinct numbers
 * to tell the figures apart.
 */
export function planSessionSummary(): SessionUsageSummary {
  const base = replayedSessionSummary();
  return {
    ...base,
    cost: {
      ...base.cost,
      realMicroUsd: 412_300,
      realApproximate: true,
      requestsWithoutReal: 2,
      byBasis: { apiKey: 4, planWithoutEstimate: 2, unknown: 0 },
    },
    rate: { ...base.rate, realMicroUsdPerHour: 1_800_000 },
  };
}

/** A summary of a session with no usage source: no chip is shown for it. */
export function noUsageSourceSummary(): SessionUsageSummary {
  const base = replayedSessionSummary();
  const { context: _context, ...withoutContext } = base;
  return {
    ...withoutContext,
    usageSource: false,
    requests: 0,
    cost: {
      ...base.cost,
      apiEquivalentMicroUsd: 0,
      realMicroUsd: 0,
      byModel: [],
      byRole: [],
      byAccount: [],
      byKind: {
        uncachedInput: 0,
        cacheRead: 0,
        cacheWrite5m: 0,
        cacheWrite1h: 0,
        cacheWriteDefault: 0,
        output: 0,
        webSearch: 0,
      },
      byBasis: { apiKey: 0, planWithoutEstimate: 0, unknown: 0 },
    },
    rate: {
      windowMinutes: 5,
      apiEquivalentMicroUsdPerHour: 0,
      realMicroUsdPerHour: 0,
      history: { apiEquivalentMicroUsdPerHour: [], realMicroUsdPerHour: [] },
    },
  };
}
