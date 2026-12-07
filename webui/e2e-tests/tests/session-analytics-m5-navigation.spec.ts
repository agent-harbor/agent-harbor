/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Analytics M5 — top-bar Analytics navigation (Playwright e2e).
 *
 * e2e_webui_analytics_navigation: the top-bar "Analytics" entry opens the
 * Analytics screen at the installation-wide (global) scope and renders the
 * metric sections from the rolled-up records.
 *
 * Only the network/API boundary is mocked: the `GET /api/v1/analytics` rollup
 * is doubled via `page.route`; navigation and rendering are exercised for real.
 */

import { expect, test } from '@playwright/test';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

const GLOBAL_ROLLUP = {
  scope: 'global',
  scopeId: '',
  counters: [
    { metric: 'prevented_halt', bucket: 'leaf=proxy.rate_limit', value: 12 },
    { metric: 'tokens', bucket: 'input', value: 4200 },
    { metric: 'tokens', bucket: 'output', value: 900 },
    { metric: 'model_requests', bucket: 'model=claude-opus', value: 8 },
  ],
  samples: [],
  snapshotFootprint: {
    snapshotCount: 20,
    totalNominalBytes: 1024 * 1024 * 1024,
    totalReclaimableBytes: 256 * 1024 * 1024,
    reclaimableReportable: true,
  },
};

test.describe('Session-Analytics M5 — top-bar navigation', () => {
  test('e2e_webui_analytics_navigation', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('sa-m5-navigation');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');

    await context.setSessionsState([]);
    await defaultContext.setSessionsState([]);

    // The analytics rollup endpoint (mocked network boundary).
    await page.route(/\/api\/v1\/analytics(\?.*)?$/, route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(GLOBAL_ROLLUP),
      }),
    );

    try {
      // Land on the dashboard, then use the top-bar Analytics entry.
      await context.gotoWithMockData(page, '/', '[data-testid="nav-analytics"]');
      await page.getByTestId('nav-analytics').click();

      const screen = page.getByTestId('analytics-screen');
      await expect(screen).toBeVisible();
      // The nav entry opens the screen at the global scope.
      await expect(screen).toHaveAttribute('data-scope', 'global');

      // Metric sections render from the rolled-up records.
      await expect(page.getByTestId('analytics-halts-total')).toHaveText('12');
      await expect(page.getByTestId('analytics-tokens-total')).toHaveText('5100');
      await expect(page.getByTestId('analytics-models')).toContainText('claude-opus');
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });
});
