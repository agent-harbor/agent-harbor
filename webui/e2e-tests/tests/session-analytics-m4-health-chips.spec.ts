/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Analytics M4 — Task Details health chips (Playwright e2e).
 *
 * e2e_webui_task_details_health_chips: the Task Details header shows the
 * "N halts prevented" and "N changes recorded · S MB" chips with correct values
 * and deep-link targets (halts -> the halts popup, whose Open analytics opens
 * the Session Analytics session view; changes -> Snapshot Browser).
 *
 * Only the network/API boundary is mocked: the session's event stream (the
 * objective source events plus the host's prevented-halts publications) is
 * provided through the mock control API, and the session fs-snapshots
 * footprint is stubbed via `page.route`.
 */

import { expect, test } from '@playwright/test';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

const MB = 1024 * 1024;

const SESSION_ID = 'sa-m4-chips-session';
const PROMPT = 'Implement user authentication with JWT';

// The session's event stream as a host serves it
// (`specs/Prevented-Halts-Metric.md` PHM-AREQ1): the objective source events —
// a Manager resume, one rate-limit episode recorded twice, one anti-halting
// recovery — each followed by the host's PUBLICATION of the running count. The
// retried rate-limit record publishes nothing, because the dedup lives in the
// host's one computation. The chip reads the publications; it counts nothing,
// so the final `prevented_halts` level (3) is what it shows.
// Each publication carries its non-zero leaves (keys and counts); the halts
// popup names them from the server's leaf table.
const RECENT_EVENTS = [
  { type: 'session_resumed', deliverer: 'manager', timestamp: 1000 },
  {
    type: 'prevented_halts',
    count: 1,
    leaves: [{ leaf: 'manager.continue', count: 1 }],
    timestamp: 1000,
  },
  { type: 'proxy_rate_limit_absorbed', upstreamRequestId: 'req-1', attempts: 2, timestamp: 1100 },
  {
    type: 'prevented_halts',
    count: 2,
    leaves: [
      { leaf: 'proxy.rate_limit', count: 1 },
      { leaf: 'manager.continue', count: 1 },
    ],
    timestamp: 1100,
  },
  { type: 'proxy_rate_limit_absorbed', upstreamRequestId: 'req-1', attempts: 3, timestamp: 1150 },
  { type: 'anti_halting_resume_confirmed', interventionId: 'inc-9', timestamp: 1200 },
  {
    type: 'prevented_halts',
    count: 3,
    leaves: [
      { leaf: 'proxy.rate_limit', count: 1 },
      { leaf: 'manager.continue', count: 1 },
      { leaf: 'stall.unknown', count: 1 },
    ],
    timestamp: 1200,
  },
];

const FS_SNAPSHOTS_RESPONSE = {
  snapshots: [
    {
      id: 'chg-1',
      ts: 1,
      label: 'edit config',
      provider: 'zfs',
      snapshot: { id: 'r1', contentId: 'c1', sizeBytes: 0, createdAt: '2026-07-01T00:00:00Z' },
      nominalBytes: 200 * MB,
      reclaimableBytes: 150 * MB,
      reportability: 'reportable',
      branchable: true,
      usedInBranches: [],
    },
  ],
  total: 3,
  footprint: {
    snapshotCount: 3,
    totalNominalBytes: 512 * MB,
    totalReclaimableBytes: 250 * MB,
    reclaimableReportable: true,
  },
};

test.describe('Session-Analytics M4 — Task Details health chips', () => {
  test('e2e_webui_task_details_health_chips', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('sa-m4-health-chips');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');

    const sessions = [
      {
        id: SESSION_ID,
        status: 'running',
        prompt: PROMPT,
        startedAt: '2026-07-01T10:00:00Z',
        agent: { type: 'claude', version: 'latest' },
        runtime: { type: 'local' },
        recent_events: RECENT_EVENTS,
      },
    ];
    await context.setSessionsState(sessions);
    await defaultContext.setSessionsState(sessions);

    // Standalone-session route: no task-scoped sessions.
    await page.route(`**/api/v1/tasks/${SESSION_ID}/sessions`, route =>
      route.fulfill({ status: 404, contentType: 'application/json', body: '{}' }),
    );
    // The session GET carries the stream's events (source + publications).
    await page.route(new RegExp(`/api/v1/sessions/${SESSION_ID}(\\?.*)?$`), route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          id: SESSION_ID,
          status: 'running',
          prompt: PROMPT,
          createdAt: '2026-07-01T10:00:00Z',
          recent_events: RECENT_EVENTS,
          links: {
            self: `/api/v1/sessions/${SESSION_ID}`,
            events: `/api/v1/sessions/${SESSION_ID}/events`,
            logs: `/api/v1/sessions/${SESSION_ID}/logs`,
          },
        }),
      }),
    );
    // Footprint / recorded-change data.
    await page.route(new RegExp(`/api/v1/sessions/${SESSION_ID}/fs-snapshots(\\?.*)?$`), route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(FS_SNAPSHOTS_RESPONSE),
      }),
    );
    // Analytics rollup for the deep-link destination (SA M5 Analytics screen).
    await page.route(/\/api\/v1\/analytics(\?.*)?$/, route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          scope: 'session',
          scopeId: SESSION_ID,
          counters: [
            { metric: 'prevented_halt', bucket: 'leaf=proxy.rate_limit', value: 1 },
            { metric: 'prevented_halt', bucket: 'leaf=manager.continue', value: 1 },
            { metric: 'prevented_halt', bucket: 'leaf=stall.unknown', value: 1 },
          ],
          samples: [],
          snapshotFootprint: FS_SNAPSHOTS_RESPONSE.footprint,
        }),
      }),
    );

    try {
      await context.gotoWithMockData(page, `/tasks/${SESSION_ID}`, '[data-testid="task-details"]');

      const chips = page.getByTestId('task-health-chips');
      await expect(chips).toBeVisible();

      const haltsChip = page.getByTestId('task-health-chip-halts-prevented');
      await expect(haltsChip).toContainText('3 halts prevented');
      await expect(haltsChip).toHaveAttribute('data-nav-target', 'analytics-session');
      await expect(haltsChip).toHaveAttribute(
        'data-nav-route',
        `/analytics/sessions/${SESSION_ID}`,
      );

      const changesChip = page.getByTestId('task-health-chip-changes-recorded');
      await expect(changesChip).toContainText('3 changes recorded · 512 MB');
      await expect(changesChip).toHaveAttribute('data-nav-target', 'snapshot-browser');

      // The halts chip opens the halts popup (SVSB-AREQ19), its rows named
      // from the leaf table the server serves (three leaves, three sources:
      // no heading; the lone stall row carries the note); its last row,
      // Open analytics, opens the Session Analytics screen (SA M5) at
      // session scope for this session.
      await haltsChip.click();
      const popup = page.getByTestId('halts-popup');
      await expect(popup).toBeVisible();
      await expect(popup.locator('[data-halts-popup-row="leaf"]')).toHaveCount(3);
      await expect(popup.locator('[data-halts-popup-row="heading"]')).toHaveCount(0);
      await expect(popup.locator('[data-halts-popup-row="note"]')).toHaveCount(1);
      await popup.locator('[data-halts-popup-row="openAnalytics"]').click();
      const analyticsScreen = page.getByTestId('analytics-screen');
      await expect(analyticsScreen).toBeVisible();
      await expect(analyticsScreen).toHaveAttribute('data-scope', 'session');
      await expect(analyticsScreen).toHaveAttribute('data-scope-id', SESSION_ID);
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });
});
