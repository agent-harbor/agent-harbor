/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * NSP5: the task page shows the focused session's contraction record
 * (specs/WebUI-Task-Details-Page.md, "The contraction record"), read from its
 * admitted contract (`GET /api/v1/sessions/{id}/execution-contract`,
 * `contract.contraction`): each removed repository with why it was removed,
 * or "full selection: nothing removed".
 *
 * Mocks: the session, its timeline and the starting-point reads come from the
 * M66 task-details fixture (mock server plus `page.route`, as the M66 spec
 * does); the execution contract is fulfilled with `page.route`, because the
 * contract record is produced by admission in the REST server, which this
 * browser suite does not run. The assertions are on rendered text only.
 */

import { expect, type Page, test } from '@playwright/test';
import type { ContractContraction } from '@agent-harbor/rest-client';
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

function contractRecord(contraction: ContractContraction) {
  return {
    id: 'ctr_nsp5_contraction',
    digest: 'sha256:nsp5-contract',
    contract: {
      schemaVersion: 1,
      fields: {},
      grants: {},
      contraction,
      policyRevision: 'sha256:nsp5-policy',
    },
    origins: {},
    caller: { kind: 'manual' },
    sessionId: leafSessionId,
    createdAt: '2026-07-06T08:01:00Z',
  };
}

/** Admission offered a contraction: two repositories removed, each with its own reason. */
const offeredContraction: ContractContraction = {
  startingPoint: 'nsp-agent-harbor-full',
  artifact: 'sha256:nsp5-publication',
  cacheMode: 'composable',
  remainingRepositories: ['agent-harbor', 'docs'],
  removedRepositories: ['infra', 'platform'],
  removedArtifacts: ['sha256:nsp5-infra', 'sha256:nsp5-platform'],
  reason: 'admission offered the largest admissible selection',
  removalReasons: {
    infra: 'provider openai is not allowed on infra',
    platform: 'platform is classified private: hosted agents are excluded',
  },
};

const fullSelection: ContractContraction = {
  startingPoint: 'nsp-agent-harbor-full',
  artifact: 'sha256:nsp5-publication',
  cacheMode: 'whole-workspace',
  remainingRepositories: ['agent-harbor', 'docs', 'infra', 'platform'],
};

/** Open the M66 task page with the focused session's contract fulfilled as `contraction`. */
async function openTaskPage(
  page: Page,
  contraction: ContractContraction,
  name: string,
): Promise<{ cleanup: () => Promise<void>; contractReads: () => number }> {
  const mockServer = new MockServerClient();
  const context = mockServer.createTestContext(name);
  const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');
  await seedM66StartingPointMockResponses(context);
  await seedM66StartingPointMockResponses(defaultContext);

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
  await fulfillJson(
    page,
    '**/api/v1/starting-points/branch-maintenance/status',
    branchMaintenanceStatusResponse,
  );
  await fulfillJson(page, '**/api/v1/starting-points/gc/status', imageGcStatusResponse);

  let reads = 0;
  await page.route(`**/api/v1/sessions/${leafSessionId}/execution-contract`, async route => {
    reads += 1;
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(contractRecord(contraction)),
    });
  });

  await context.gotoWithMockData(page, `/tasks/${taskId}`, '[data-testid="task-details"]');
  // A running session opens on its Terminal (TUI) view; the record is a card
  // of the Activity (GUI) view, which stays mounted but hidden until chosen.
  await page.getByTestId('center-view-tab-activity').click();
  await expect(page.getByTestId('center-view-tab-activity')).toHaveAttribute(
    'aria-selected',
    'true',
  );
  return {
    cleanup: async () => {
      await context.cleanup();
      await defaultContext.cleanup();
    },
    contractReads: () => reads,
  };
}

test.describe('NSP5 task details contraction record', () => {
  test('e2e_nsp5_contraction_task_details_lists_each_removed_repository_with_its_reason', async ({
    page,
  }) => {
    const opened = await openTaskPage(page, offeredContraction, 'nsp5-contraction-removed');
    try {
      const panel = page.getByTestId('contraction-panel');
      await expect(panel).toBeVisible({ timeout: 15_000 });
      await expect(panel).toHaveAttribute('data-full-selection', 'false');
      await expect(panel.getByTestId('contraction-starting-point')).toHaveText(
        'nsp-agent-harbor-full',
      );
      await expect(panel.getByTestId('contraction-cache-mode')).toHaveText('composable');
      await expect(panel.getByTestId('contraction-remaining')).toHaveText(
        'remaining agent-harbor, docs',
      );

      // Vacuity: the record removes repositories, and the panel lists every one.
      const removed = panel.getByTestId('contraction-removed-repository');
      const expected = offeredContraction.removedRepositories ?? [];
      expect(expected.length).toBeGreaterThan(0);
      await expect(removed).toHaveCount(expected.length);
      for (const repository of expected) {
        const reason = offeredContraction.removalReasons?.[repository];
        expect(reason, `fixture reason for ${repository}`).toBeTruthy();
        const row = panel.locator(
          `[data-testid="contraction-removed-repository"][data-repository="${repository}"]`,
        );
        // The canonical text the CLI and the TUI print too.
        await expect(row).toHaveText(`removed ${repository}: ${reason}`);
      }
      await expect(panel.getByTestId('contraction-full-selection')).toHaveCount(0);

      // The artifacts are behind the card's expand control.
      await panel.hover();
      await panel.getByTestId('card-expand-button').click();
      await expect(panel.getByTestId('contraction-artifacts')).toContainText('sha256:nsp5-infra');

      // Read once for the focused session, not polled.
      await page.waitForTimeout(1_000);
      expect(opened.contractReads()).toBe(1);
    } finally {
      await opened.cleanup();
    }
  });

  test('e2e_nsp5_contraction_task_details_says_full_selection_when_nothing_is_removed', async ({
    page,
  }) => {
    const opened = await openTaskPage(page, fullSelection, 'nsp5-contraction-full');
    try {
      const panel = page.getByTestId('contraction-panel');
      await expect(panel).toBeVisible({ timeout: 15_000 });
      await expect(panel).toHaveAttribute('data-full-selection', 'true');
      await expect(panel.getByTestId('contraction-full-selection')).toHaveText(
        'full selection: nothing removed',
      );
      await expect(panel.getByTestId('contraction-removed-repository')).toHaveCount(0);
      await expect(panel.getByTestId('contraction-remaining')).toHaveText(
        'remaining agent-harbor, docs, infra, platform',
      );
    } finally {
      await opened.cleanup();
    }
  });
});
