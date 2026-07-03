/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Platform-Analytics PM3 — per-user prompt feed (Playwright e2e).
 *
 * e2e_prompt_feed_single_user: on the COMMERCIAL platform, scoping the global
 * Analytics view to a selected user renders that user's prompt feed — only their
 * authored messages (task prompts, follow-up instructions, feedback responses)
 * shown prominently with agent responses/activity as secondary context — and
 * each item links into its session activity timeline and Task Details.
 *
 * The companion gating + no-scoring assertions (absent in open-source
 * deployments; gated to authorized roles / the review policy; no automated
 * prompt-quality verdict) are covered by the Vitest scenario tests
 * `test_prompt_feed_access_control` and `test_prompt_feed_no_automated_scoring`
 * (webui/app/src/test/__tests__/platform-analytics-pm3-scenario.test.tsx).
 *
 * Only the network/API boundary is mocked: platform capabilities + `/user/me`
 * (an authorized admin reviewer), the `GET /api/v1/analytics` rollup, the
 * `GET /api/v1/platform/analytics` commercial payload (which selects the scoped
 * user) and the `GET /api/v1/platform/analytics/prompt-feed` feed payload are
 * doubled via `page.route`. Navigation and rendering are exercised for real.
 */

import { expect, test, type Page } from '@playwright/test';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

const GLOBAL_ROLLUP = {
  scope: 'global',
  scopeId: '',
  counters: [{ metric: 'tokens', bucket: 'input', value: 4200 }],
  samples: [],
  snapshotFootprint: {
    snapshotCount: 20,
    totalNominalBytes: 1024 * 1024 * 1024,
    totalReclaimableBytes: 256 * 1024 * 1024,
    reclaimableReportable: true,
  },
};

// The commercial payload determines the scoped user (the top per-user token
// entry): Alice, whose prompt feed is then fetched.
const PLATFORM_ANALYTICS = {
  perUserTokens: [
    { userId: 'u-alice', displayName: 'Alice', input: 1000, output: 400, cached: 100 },
    { userId: 'u-bob', displayName: 'Bob', input: 200, output: 50, cached: 0 },
  ],
  servedTokens: [],
  rateTable: [],
  perUserActivity: [],
  perUserConcurrency: [],
};

const PROMPT_FEED = {
  userId: 'u-alice',
  items: [
    {
      id: 'm-1',
      authorUserId: 'u-alice',
      authorDisplayName: 'Alice',
      kind: 'task_prompt',
      text: 'Implement the login page.',
      authoredAt: '2026-06-01T09:00:00Z',
      sessionId: 'sess-1',
      taskId: 'task-1',
      projectId: 'proj-web',
      agent: 'claude-code',
      model: 'claude-opus',
      context: [{ kind: 'agent_response', summary: 'Agent: created LoginPage.tsx.' }],
    },
    {
      id: 'm-2',
      authorUserId: 'u-alice',
      authorDisplayName: 'Alice',
      kind: 'feedback_response',
      text: 'Yes, use the dark theme.',
      authoredAt: '2026-06-02T11:00:00Z',
      sessionId: 'sess-2',
      taskId: 'task-2',
      projectId: 'proj-cli',
      agent: 'codex',
      model: 'gpt-4o',
      context: [],
    },
    // A message authored by a different user — must NOT appear in Alice's feed.
    {
      id: 'm-bob',
      authorUserId: 'u-bob',
      authorDisplayName: 'Bob',
      kind: 'task_prompt',
      text: "Bob's prompt that must not appear.",
      authoredAt: '2026-06-03T12:00:00Z',
      sessionId: 'sess-bob',
      taskId: 'task-bob',
      context: [],
    },
  ],
  reviewPolicy: {
    reviewedUserId: 'u-alice',
    allowedReviewerRoles: ['admin', 'owner'],
    allowedReviewerUserIds: ['u-manager'],
  },
};

/**
 * Enable the commercial platform with the prompt feed: capabilities with
 * `commercialAnalytics` + `promptFeed` true, plus an authenticated admin
 * `/user/me` (an authorized reviewer per the review policy).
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
        promptFeed: true,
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

test.describe('Platform-Analytics PM3 — per-user prompt feed', () => {
  test('e2e_prompt_feed_single_user', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('pm3-prompt-feed');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');

    await context.setSessionsState([]);
    await defaultContext.setSessionsState([]);

    await enableCommercialPlatform(page);

    await page.route(/\/api\/v1\/analytics(\?.*)?$/, route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(GLOBAL_ROLLUP),
      }),
    );
    await page.route('**/api/v1/platform/analytics', route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(PLATFORM_ANALYTICS),
      }),
    );
    await page.route('**/api/v1/platform/analytics/prompt-feed**', route =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(PROMPT_FEED),
      }),
    );

    try {
      await context.gotoWithMockData(page, '/', '[data-testid="nav-analytics"]');
      await page.getByTestId('nav-analytics').click();

      const screen = page.getByTestId('analytics-screen');
      await expect(screen).toBeVisible();

      // The prompt feed renders scoped to Alice (the selected user).
      await expect(page.getByTestId('prompt-feed')).toBeVisible();
      await expect(page.getByTestId('prompt-feed-user')).toHaveText('u-alice');

      // Only Alice's authored messages appear (newest-first: m-2, m-1); Bob's is
      // excluded.
      const items = page.getByTestId('prompt-feed-item');
      await expect(items).toHaveCount(2);
      const feed = page.getByTestId('prompt-feed');
      await expect(feed).toContainText('Implement the login page.');
      await expect(feed).toContainText('Yes, use the dark theme.');
      await expect(feed).not.toContainText("Bob's prompt that must not appear.");

      // The user's message is prominent; agent output shows as secondary context.
      await expect(page.getByTestId('prompt-feed-item-context').first()).toContainText(
        'Agent: created LoginPage.tsx.',
      );

      // Each item links into its session timeline + Task Details.
      const sessionLinks = page.getByTestId('prompt-feed-item-session-link');
      await expect(sessionLinks).toHaveCount(2);
      await expect(sessionLinks.first()).toHaveAttribute('href', '/analytics/sessions/sess-2');
      const taskLinks = page.getByTestId('prompt-feed-item-task-link');
      await expect(taskLinks.first()).toHaveAttribute('href', '/tasks/task-2');
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });
});
