/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Platform-Analytics PM2 — commercial Analytics views (Playwright e2e).
 *
 * e2e_commercial_analytics_views: on the COMMERCIAL platform the global
 * Analytics view renders all commercial metrics — per-user token totals,
 * equivalent API-rate cost per subscription (with its per-model token table +
 * aggregates), per-user session-activity breakdowns, and average concurrent
 * sessions per user — appended below the open-source metric sections.
 *
 * The companion gating assertion (the commercial sections are ABSENT in
 * open-source deployments) is covered by the Vitest scenario test
 * `test_commercial_analytics_gated`
 * (webui/app/src/test/__tests__/platform-analytics-pm2-scenario.test.tsx),
 * because the OSS shell never mocks the capability endpoint.
 *
 * Only the network/API boundary is mocked: platform capabilities + `/user/me`,
 * the `GET /api/v1/analytics` rollup, and the `GET /api/v1/platform/analytics`
 * commercial payload are doubled via `page.route`. Navigation and rendering are
 * exercised for real.
 */

import { expect, test, type Page } from '@playwright/test';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

const GLOBAL_ROLLUP = {
  scope: 'global',
  scopeId: '',
  counters: [
    { metric: 'prevented_halt', bucket: 'kind=proxy', value: 12 },
    { metric: 'tokens', bucket: 'input', value: 4200 },
    { metric: 'tokens', bucket: 'output', value: 900 },
  ],
  samples: [],
  snapshotFootprint: {
    snapshotCount: 20,
    totalNominalBytes: 1024 * 1024 * 1024,
    totalReclaimableBytes: 256 * 1024 * 1024,
    reclaimableReportable: true,
  },
};

const PLATFORM_ANALYTICS = {
  perUserTokens: [
    { userId: 'u-alice', displayName: 'Alice', input: 1000, output: 400, cached: 100 },
    { userId: 'u-bob', displayName: 'Bob', input: 200, output: 50, cached: 0 },
  ],
  servedTokens: [
    { account: 'acct-anthropic', model: 'claude-opus', direction: 'input', tokens: 1_000_000 },
    { account: 'acct-anthropic', model: 'claude-opus', direction: 'output', tokens: 500_000 },
    { account: 'acct-openai', model: 'gpt-4o', direction: 'input', tokens: 2_000_000 },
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
 * Enable the commercial platform: capabilities with `commercialAnalytics: true`
 * plus an authenticated admin `/user/me`, so the route fetches and renders the
 * commercial analytics sections.
 */
async function enableCommercialPlatform(page: Page): Promise<void> {
  await page.route('**/api/v1/platform/capabilities', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        mode: 'hosted',
        auth: true,
        billing: true,
        teams: true,
        managedExecutors: true,
        pdfExport: true,
        commercialAnalytics: true,
      }),
    });
  });
  await page.route('**/api/v1/user/me', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        id: 'u-admin',
        email: 'admin@analytics.test',
        name: 'Admin',
        orgId: 'org-1',
        orgRole: 'admin',
      }),
    });
  });
}

test.describe('Platform-Analytics PM2 — commercial Analytics views', () => {
  test('e2e_commercial_analytics_views', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('pm2-commercial-views');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');

    await context.setSessionsState([]);
    await defaultContext.setSessionsState([]);

    await enableCommercialPlatform(page);

    // The OSS analytics rollup (mocked network boundary).
    await page.route(/\/api\/v1\/analytics(\?.*)?$/, route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(GLOBAL_ROLLUP),
      }),
    );

    // The commercial platform-analytics payload (mocked network boundary).
    await page.route('**/api/v1/platform/analytics', route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(PLATFORM_ANALYTICS),
      }),
    );

    try {
      await context.gotoWithMockData(page, '/', '[data-testid="nav-analytics"]');
      await page.getByTestId('nav-analytics').click();

      // The open-source screen renders at the global scope.
      const screen = page.getByTestId('analytics-screen');
      await expect(screen).toBeVisible();
      await expect(screen).toHaveAttribute('data-scope', 'global');

      // The commercial sections render below it.
      await expect(page.getByTestId('commercial-analytics')).toBeVisible();

      // 1) Per-user token totals, scoped to the selected (top) user (Alice: 1500).
      await expect(page.getByTestId('commercial-per-user-tokens-total')).toHaveText('1500');

      // 2) Equivalent cost per subscription + per-model token table + aggregates.
      const subs = page.getByTestId('commercial-subscription');
      await expect(subs).toHaveCount(2);
      await expect(page.getByTestId('commercial-cost-global')).toHaveText('$57.50');
      await expect(page.getByTestId('commercial-per-subscription')).toContainText('claude-opus');
      await expect(page.getByTestId('commercial-per-subscription')).toContainText('gpt-4o');
      // The unpriced model is reported tokens-only.
      await expect(page.getByTestId('commercial-per-subscription')).toContainText('unpriced');

      // 3) Per-user activity + average concurrent sessions.
      await expect(page.getByTestId('commercial-activity-row')).toHaveCount(2);
      await expect(page.getByTestId('commercial-concurrency-row')).toHaveCount(2);
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });
});
