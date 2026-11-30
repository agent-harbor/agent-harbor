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
  startingPointId,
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
 * the chips on 2026-11-18 and then decided "The starting point is a timeline
 * event": a session launched from a starting-point image opens with a STARTED
 * event at the top of the activity timeline ("Started from <starting point> ·
 * build … · image …"), its details behind the card's expand control, and the
 * build and image cleanup raised only when pending or failed. The maintenance
 * and GC statuses are read once for the session, not polled.
 */
test.describe('Complete REST M66 Task Details starting-point observability', () => {
  test('e2e_complete_rest_m66_task_details_shows_the_starting_point_as_the_first_timeline_event', async ({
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

      // No chips in the status bar or the header.
      await expect(page.getByTestId('task-details-starting-point-summary')).toHaveCount(0);
      await expect(page.getByTestId('task-details-starting-point-maintenance-status')).toHaveCount(
        0,
      );
      await expect(page.getByTestId('task-details-starting-point-image-gc-status')).toHaveCount(0);

      // The STARTED event leads the timeline. A running session opens on its
      // Terminal (TUI) view; the timeline is the Activity (GUI) view, mounted
      // but hidden until chosen.
      await page.getByTestId('center-view-tab-activity').click();
      await expect(page.getByTestId('center-view-tab-activity')).toHaveAttribute(
        'aria-selected',
        'true',
      );
      const event = page.getByTestId('starting-point-event');
      await expect(event).toBeVisible({ timeout: 10_000 });
      const feed = page.getByTestId('activity-timeline-scroll-container');
      await expect(feed.getByTestId('activity-card').first()).toHaveAttribute(
        'data-card-type',
        'started',
      );
      await expect(event.getByTestId('starting-point-name')).toHaveText(startingPointId);
      const headline = event.getByTestId('starting-point-headline');
      await expect(headline).toContainText(`Started from ${startingPointId}`);
      await expect(headline).toContainText('build');
      await expect(headline).toContainText('image');
      // The fixture's build is current: not raised. Its cleanup has an
      // unfinished cloud image intent: raised as pending.
      await expect(event.getByTestId('starting-point-alert-build')).toHaveCount(0);
      await expect(event.getByTestId('starting-point-alert-image-cleanup')).toHaveAttribute(
        'data-tone',
        'pending',
      );
      // The details the chips' tooltips carried, behind the expand control.
      await event.hover();
      await event.getByTestId('card-expand-button').click();
      await expect(event.getByTestId('starting-point-details')).toContainText(startingPointId);

      // Read once for the session, not polled.
      await page.waitForTimeout(1_000);
      expect(branchMaintenanceStatusRequests).toBe(1);
      expect(imageGcStatusRequests).toBe(1);
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });
});
