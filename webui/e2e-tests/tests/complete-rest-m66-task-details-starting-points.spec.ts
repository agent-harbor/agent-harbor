/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, type Page, test } from '@playwright/test';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';
import {
  branchMaintenanceStatusResponse,
  branchesResponse,
  diffResponse,
  feedbackResponse,
  filesResponse,
  imageGcStatusResponse,
  leafSessionId,
  milestonesResponse,
  seedM66StartingPointMockResponses,
  semanticSearchStatusResponse,
  sessionDetailsResponse,
  taskId,
  taskSessionsResponse,
  timelineResponse,
} from '../test-helpers/m66-task-details-starting-points';

async function fulfillJson(page: Page, urlPattern: string | RegExp, body: unknown): Promise<void> {
  await page.route(urlPattern, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(body),
    });
  });
}

/*
 * The task page once drew the focused session's starting point, its branch
 * maintenance and the image GC as status-bar chips (M66). The operator removed
 * them on 2026-11-18 ("technical information that's not that relevant"), so the
 * page now loads a session launched from a starting-point image without
 * drawing those chips or asking the server for the maintenance and GC statuses.
 */
test.describe('Complete REST M66 Task Details starting-point observability', () => {
  test('e2e_complete_rest_m66_task_details_omits_starting_point_chips_and_status_fetches', async ({
    page,
  }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('complete-rest-m66-task-details-starting-points');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');

    await seedM66StartingPointMockResponses(context);
    await seedM66StartingPointMockResponses(defaultContext);

    let branchMaintenanceStatusRequests = 0;
    let imageGcStatusRequests = 0;

    await fulfillJson(page, `**/api/v1/tasks/${taskId}/sessions`, taskSessionsResponse);
    await page.route(`**/api/v1/sessions/${leafSessionId}/events`, async route => {
      await route.fulfill({
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
        body: '',
      });
    });
    await fulfillJson(page, `**/api/v1/sessions/${leafSessionId}/timeline`, timelineResponse);
    await fulfillJson(page, `**/api/v1/sessions/${leafSessionId}/diff`, diffResponse);
    await fulfillJson(page, `**/api/v1/sessions/${leafSessionId}/files**`, filesResponse);
    await fulfillJson(page, `**/api/v1/sessions/${leafSessionId}/fs-snapshots**`, {
      snapshots: [],
    });
    await fulfillJson(page, `**/api/v1/sessions/${leafSessionId}/sudo-approvals**`, {
      approvals: [],
    });
    await fulfillJson(
      page,
      new RegExp(`/api/v1/sessions/${leafSessionId}(?:\\?.*)?$`),
      sessionDetailsResponse,
    );
    await fulfillJson(page, '**/api/v1/branches?**', branchesResponse);
    await fulfillJson(page, `**/api/v1/tasks/${taskId}/feedback?**`, feedbackResponse);
    await fulfillJson(page, `**/api/v1/tasks/${taskId}/milestones`, milestonesResponse);
    await fulfillJson(page, '**/api/v1/semantic-search/status?**', semanticSearchStatusResponse);

    await page.route('**/api/v1/starting-points/branch-maintenance/status', async route => {
      branchMaintenanceStatusRequests += 1;
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(branchMaintenanceStatusResponse),
      });
    });

    await page.route('**/api/v1/starting-points/gc/status', async route => {
      imageGcStatusRequests += 1;
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(imageGcStatusResponse),
      });
    });

    try {
      await context.gotoWithMockData(page, `/tasks/${taskId}`, '[data-testid="task-details"]');
      await expect(page.getByTestId('task-details-status-bar')).toBeVisible({ timeout: 10_000 });
      await page.waitForLoadState('networkidle');

      await expect(page.getByTestId('task-details-starting-point-summary')).toHaveCount(0);
      await expect(page.getByTestId('task-details-starting-point-maintenance-status')).toHaveCount(
        0,
      );
      await expect(page.getByTestId('task-details-starting-point-image-gc-status')).toHaveCount(0);

      expect(branchMaintenanceStatusRequests).toBe(0);
      expect(imageGcStatusRequests).toBe(0);
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });
});
