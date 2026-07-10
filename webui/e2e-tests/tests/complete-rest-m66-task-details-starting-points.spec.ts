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
  expectedStartingPointObservability,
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

test.describe('Complete REST M66 Task Details starting-point observability', () => {
  test('e2e_complete_rest_m66_task_details_renders_starting_point_observability', async ({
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
      const branchMaintenanceRequest = page.waitForRequest(request =>
        request.url().includes('/api/v1/starting-points/branch-maintenance/status'),
      );
      const imageGcRequest = page.waitForRequest(request =>
        request.url().includes('/api/v1/starting-points/gc/status'),
      );

      await context.gotoWithMockData(page, `/tasks/${taskId}`, '[data-testid="task-details"]');
      await branchMaintenanceRequest;
      await imageGcRequest;

      await expect(page.getByTestId('task-details-starting-point-summary')).toBeVisible({
        timeout: 10_000,
      });
      await expect(page.getByTestId('task-details-selected-starting-point-id')).toHaveText(
        expectedStartingPointObservability.selectedStartingPointId,
      );
      await expect(page.getByTestId('task-details-selected-artifact-identity')).toHaveText(
        expectedStartingPointObservability.selectedArtifactIdentity,
      );
      await expect(page.getByTestId('task-details-starting-point-fallback-reason')).toHaveText(
        expectedStartingPointObservability.fallbackReason,
      );

      await expect(
        page.getByTestId('task-details-starting-point-maintenance-status'),
      ).toBeVisible();
      await expect(page.getByTestId('task-details-starting-point-maintenance-state')).toHaveText(
        expectedStartingPointObservability.branchMaintenanceState,
      );
      await expect(page.getByTestId('task-details-starting-point-maintenance-commit')).toHaveText(
        expectedStartingPointObservability.branchMaintenanceCommit,
      );
      await expect(
        page.getByTestId('task-details-starting-point-maintenance-selected-artifact'),
      ).toHaveText(expectedStartingPointObservability.branchMaintenanceSelectedArtifact);
      await expect(page.getByTestId('task-details-starting-point-maintenance-message')).toHaveText(
        expectedStartingPointObservability.branchMaintenanceMessage,
      );

      await expect(page.getByTestId('task-details-starting-point-image-gc-status')).toBeVisible();
      await expect(page.getByTestId('task-details-starting-point-image-gc-state')).toHaveText(
        expectedStartingPointObservability.imageGcState,
      );
      await expect(page.getByTestId('task-details-starting-point-image-gc-count')).toHaveText(
        expectedStartingPointObservability.imageGcCount,
      );
      await expect(page.getByTestId('task-details-starting-point-image-gc-intents')).toHaveText(
        expectedStartingPointObservability.imageGcIntents,
      );
      await expect(page.getByTestId('task-details-starting-point-image-gc-group')).toHaveText(
        expectedStartingPointObservability.imageGcGroup,
      );
      await expect(page.getByTestId('task-details-starting-point-image-gc-message')).toHaveText(
        expectedStartingPointObservability.imageGcMessage,
      );
      await expect(page.getByTestId('task-details-starting-point-image-gc-status')).toHaveAttribute(
        'title',
        expectedStartingPointObservability.reconciliationTitle,
      );

      expect(branchMaintenanceStatusRequests).toBeGreaterThan(0);
      expect(imageGcStatusRequests).toBeGreaterThan(0);
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });
});
