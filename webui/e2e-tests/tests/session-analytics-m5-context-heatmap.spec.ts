/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Analytics M5 — context heatmap per role (Playwright e2e).
 *
 * e2e_analytics_context_heatmap_per_role: the project view renders a
 * context-size heatmap bucketed by agent role (one row per role, time-bucketed
 * columns) from the rolled-up context-occupancy samples.
 *
 * Only the network/API boundary is mocked: the session GET (for its project id)
 * and the `GET /api/v1/analytics` rollups (session + project) are doubled via
 * `page.route`; navigation, scope switching, and rendering are exercised for
 * real.
 */

import { expect, test } from '@playwright/test';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

const SESSION_ID = 'sa-m5-heatmap-session';
const PROJECT_ID = 'proj-a';

const SESSION_ROLLUP = {
  scope: 'session',
  scopeId: SESSION_ID,
  counters: [{ metric: 'prevented_halt', bucket: 'kind=proxy', value: 1 }],
  samples: [
    {
      metric: 'context_occupancy',
      bucket: `role=implementation;project=${PROJECT_ID}`,
      timestamp: 10,
      value: 0.3,
    },
  ],
  snapshotFootprint: {
    snapshotCount: 2,
    totalNominalBytes: 2 * 1024 * 1024,
    totalReclaimableBytes: 0,
    reclaimableReportable: true,
  },
};

// The project tier unions the sessions' occupancy series across roles + time.
const PROJECT_ROLLUP = {
  scope: 'project',
  scopeId: PROJECT_ID,
  counters: [{ metric: 'prevented_halt', bucket: 'kind=proxy', value: 4 }],
  samples: [
    {
      metric: 'context_occupancy',
      bucket: `role=implementation;project=${PROJECT_ID}`,
      timestamp: 10,
      value: 0.2,
    },
    {
      metric: 'context_occupancy',
      bucket: `role=implementation;project=${PROJECT_ID}`,
      timestamp: 40,
      value: 0.4,
    },
    {
      metric: 'context_occupancy',
      bucket: `role=research;project=${PROJECT_ID}`,
      timestamp: 10,
      value: 0.6,
    },
    {
      metric: 'context_occupancy',
      bucket: `role=research;project=${PROJECT_ID}`,
      timestamp: 350,
      value: 0.8,
    },
  ],
  snapshotFootprint: {
    snapshotCount: 5,
    totalNominalBytes: 5 * 1024 * 1024,
    totalReclaimableBytes: 0,
    reclaimableReportable: true,
  },
};

test.describe('Session-Analytics M5 — context heatmap per role', () => {
  test('e2e_analytics_context_heatmap_per_role', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('sa-m5-heatmap');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');

    const sessions = [
      {
        id: SESSION_ID,
        status: 'running',
        prompt: 'context heatmap fixture',
        startedAt: '2026-07-01T10:00:00Z',
        projectId: PROJECT_ID,
        agent: { type: 'claude', version: 'latest' },
        runtime: { type: 'local' },
      },
    ];
    await context.setSessionsState(sessions);
    await defaultContext.setSessionsState(sessions);

    // Session GET carries the containing project id so the Project tab appears.
    await page.route(new RegExp(`/api/v1/sessions/${SESSION_ID}(\\?.*)?$`), route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ id: SESSION_ID, status: 'running', projectId: PROJECT_ID }),
      }),
    );

    // Scope-aware analytics rollups.
    await page.route(/\/api\/v1\/analytics(\?.*)?$/, route => {
      const url = new URL(route.request().url());
      const scope = url.searchParams.get('scope');
      const body = scope === 'project' ? PROJECT_ROLLUP : SESSION_ROLLUP;
      route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(body) });
    });

    try {
      await context.gotoWithMockData(
        page,
        `/analytics/sessions/${SESSION_ID}`,
        '[data-testid="analytics-screen"]',
      );

      // Switch to the Project scope tab.
      await page.getByTestId('analytics-scope-project').click();
      await expect(page.getByTestId('analytics-screen')).toHaveAttribute('data-scope', 'project');

      // The context heatmap is bucketed by agent role: one row per role.
      const heatmap = page.getByTestId('analytics-context-heatmap');
      await expect(heatmap).toBeVisible();
      await expect(page.getByTestId('analytics-heatmap-role-implementation')).toBeVisible();
      await expect(page.getByTestId('analytics-heatmap-role-research')).toBeVisible();

      // research has two time-bucketed cells (ts 10 & 350 at 300s width).
      const researchCells = page
        .getByTestId('analytics-heatmap-role-research')
        .getByTestId('analytics-heatmap-cell');
      await expect(researchCells).toHaveCount(2);
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });
});
