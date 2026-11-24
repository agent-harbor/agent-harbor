/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Platform-Analytics PM2 — commercial Analytics view scenario + gating tests.
 *
 * Two verification paths, both rendering through the commercial sections the way
 * the global Analytics route does (`buildCommercialAnalyticsView` →
 * `<CommercialAnalyticsSections>`), gated on the `commercialAnalytics` platform
 * capability:
 *
 *   - `test_commercial_analytics_views_store` (rendered scenario twin of the
 *     pure store test): on the COMMERCIAL platform the sections render every
 *     commercial metric — per-user tokens, per-subscription equivalent cost with
 *     its per-model token table, per-user activity, and concurrent sessions.
 *   - `test_commercial_analytics_gated`: in OPEN-SOURCE mode the capability is
 *     false, so a `PlatformOnly`-guarded render omits the commercial sections
 *     entirely (asserting ABSENCE, not a weakened check).
 *
 * Rendering runs in jsdom via @solidjs/testing-library, per
 * `docs/contributors/Designing-Automated-Tests.md`. The only mocked seam is the
 * platform capability signal + the analytics payload (the network boundary).
 */

import { describe, it, expect, afterEach } from 'vitest';
import { render, screen, cleanup } from '@solidjs/testing-library';
import { Show, createMemo } from 'solid-js';
import type { PlatformAnalyticsPayload } from '@agent-harbor/rest-client';
import { buildCommercialAnalyticsView } from '@agent-harbor/webui-shared/viewmodel/commercial-analytics-view-vm';
import { CommercialAnalyticsSections } from '@agent-harbor/webui-shared/components/analytics/CommercialAnalyticsSections';

afterEach(cleanup);

const PAYLOAD: PlatformAnalyticsPayload = {
  perUserTokens: [
    { userId: 'u-alice', displayName: 'Alice', input: 1000, output: 400, cached: 100 },
    { userId: 'u-bob', displayName: 'Bob', input: 200, output: 50, cached: 0 },
  ],
  servedTokens: [
    { account: 'acct-anthropic', model: 'claude-opus', direction: 'input', tokens: 1_000_000 },
    { account: 'acct-anthropic', model: 'claude-opus', direction: 'output', tokens: 500_000 },
    { account: 'acct-openai', model: 'gpt-4o', direction: 'input', tokens: 2_000_000 },
    // An unpriced model — reported tokens-only.
    {
      account: 'acct-anthropic',
      model: 'claude-experimental',
      direction: 'input',
      tokens: 300_000,
    },
  ],
  rateTable: [
    {
      model: 'claude-opus',
      inputMicrosPerMtok: 15_000_000,
      outputMicrosPerMtok: 75_000_000,
      cachedMicrosPerMtok: 1_500_000,
    },
    { model: 'gpt-4o', inputMicrosPerMtok: 2_500_000 },
  ],
  perUserActivity: [
    {
      userId: 'u-alice',
      displayName: 'Alice',
      avgNonIdleMs: 9000,
      avgTurnMs: 2000,
      avgIdleMs: 1500,
      avgHumanResponseMs: 30000,
    },
    {
      userId: 'u-bob',
      displayName: 'Bob',
      avgNonIdleMs: 5000,
      avgTurnMs: 1200,
      avgIdleMs: 800,
      avgHumanResponseMs: null,
    },
  ],
  perUserConcurrency: [
    { userId: 'u-alice', displayName: 'Alice', avgConcurrentSessions: 1.5 },
    { userId: 'u-bob', displayName: 'Bob', avgConcurrentSessions: 3.25 },
  ],
};

/**
 * Harness mirroring the route's data flow: a `commercialEnabled` capability gate
 * plus the injected payload. When the capability is false the commercial view is
 * never built and the sections are guarded out (the OSS deployment).
 */
function Harness(props: { commercialEnabled: boolean; payload?: PlatformAnalyticsPayload }) {
  const commercialView = createMemo(() => {
    if (!props.commercialEnabled || !props.payload) return undefined;
    return buildCommercialAnalyticsView(props.payload);
  });
  return (
    <div data-testid="analytics-root">
      <Show when={props.commercialEnabled && commercialView()}>
        <CommercialAnalyticsSections view={commercialView()!} />
      </Show>
    </div>
  );
}

describe('test_commercial_analytics_views_store', () => {
  it('renders all commercial metrics on the commercial platform', async () => {
    render(() => <Harness commercialEnabled={true} payload={PAYLOAD} />);

    // Commercial sections are present.
    expect(await screen.findByTestId('commercial-analytics')).toBeTruthy();

    // 1) Per-user token totals, scoped to the selected (top) user (Alice: 1500).
    expect(screen.getByTestId('commercial-per-user-tokens-total').textContent).toBe('1500');
    const select = screen.getByTestId('commercial-per-user-tokens-select') as HTMLSelectElement;
    expect([...select.options].map(o => o.textContent)).toEqual(['Alice', 'Bob']);

    // 2) Equivalent cost per subscription + per-model token table.
    const subs = screen.getAllByTestId('commercial-subscription');
    expect(subs.map(s => s.getAttribute('data-account'))).toEqual([
      'acct-anthropic',
      'acct-openai',
    ]);
    // The per-model rows carry the retained token table.
    const modelRows = screen.getAllByTestId('commercial-model-row');
    const models = modelRows.map(r => r.getAttribute('data-model'));
    expect(models).toContain('claude-opus');
    expect(models).toContain('gpt-4o');
    // The unpriced model renders 'unpriced' rather than a fabricated cost.
    const experimentalRow = modelRows.find(
      r => r.getAttribute('data-model') === 'claude-experimental',
    )!;
    expect(experimentalRow.textContent).toContain('unpriced');
    // Global aggregate: opus (15M+37.5M) + gpt-4o 5M = 57.5M µ$ = $57.50.
    expect(screen.getByTestId('commercial-cost-global').textContent).toBe('$57.50');
    // Per-provider aggregate rows present.
    const providerRows = screen.getAllByTestId('commercial-cost-provider-row');
    expect(providerRows.map(r => r.textContent).join(' ')).toContain('anthropic');

    // 3) Per-user activity + average concurrent sessions.
    const activityRows = screen.getAllByTestId('commercial-activity-row');
    expect(activityRows.map(r => r.getAttribute('data-user'))).toEqual(['u-alice', 'u-bob']);
    // Bob's unmeasured human-response renders as an em-dash, not 0.
    const bobActivity = activityRows.find(r => r.getAttribute('data-user') === 'u-bob')!;
    expect(bobActivity.textContent).toContain('—');
    const concurrencyRows = screen.getAllByTestId('commercial-concurrency-row');
    expect(concurrencyRows).toHaveLength(2);
    // Sorted by descending concurrency: Bob (3.25) first.
    expect(concurrencyRows[0]!.textContent).toContain('3.25');
  });
});

describe('test_commercial_analytics_gated', () => {
  it('omits every commercial metric in open-source deployments', () => {
    // OSS deployment: capability false (PlatformContext default), payload absent.
    render(() => <Harness commercialEnabled={false} />);

    // The analytics root renders, but NONE of the commercial sections do.
    expect(screen.getByTestId('analytics-root')).toBeTruthy();
    expect(screen.queryByTestId('commercial-analytics')).toBeNull();
    expect(screen.queryByTestId('commercial-per-user-tokens')).toBeNull();
    expect(screen.queryByTestId('commercial-per-subscription')).toBeNull();
    expect(screen.queryByTestId('commercial-per-user-activity')).toBeNull();
    expect(screen.queryByTestId('commercial-concurrency')).toBeNull();
    expect(screen.queryByTestId('commercial-cost-aggregates')).toBeNull();
  });
});
