/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { test, expect, type Locator } from '@playwright/test';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

async function readRectsTogether(first: Locator, second: Locator) {
  const secondHandle = await second.elementHandle();
  expect(secondHandle).not.toBeNull();
  if (!secondHandle) return null;

  try {
    return await first.evaluate((firstElement, secondElement) => {
      const firstRect = firstElement.getBoundingClientRect();
      const secondRect = secondElement.getBoundingClientRect();
      return {
        first: {
          x: firstRect.x,
          y: firstRect.y,
          width: firstRect.width,
          height: firstRect.height,
        },
        second: {
          x: secondRect.x,
          y: secondRect.y,
          width: secondRect.width,
          height: secondRect.height,
        },
      };
    }, secondHandle);
  } finally {
    await secondHandle.dispose();
  }
}

async function expectLocatorInside(container: Locator, child: Locator) {
  // Read both rectangles in one browser task. The task header gains async
  // health controls during startup; separate protocol round trips can compare
  // the old parent rectangle with the newly wrapped child rectangle.
  const rects = await readRectsTogether(container, child);
  if (!rects) return;
  const containerBox = rects.first;
  const childBox = rects.second;

  const epsilon = 1;
  expect(childBox.x).toBeGreaterThanOrEqual(containerBox.x - epsilon);
  expect(childBox.y).toBeGreaterThanOrEqual(containerBox.y - epsilon);
  expect(childBox.x + childBox.width).toBeLessThanOrEqual(
    containerBox.x + containerBox.width + epsilon,
  );
  expect(childBox.y + childBox.height).toBeLessThanOrEqual(
    containerBox.y + containerBox.height + epsilon,
  );
}

async function expectLocatorsDoNotOverlap(first: Locator, second: Locator) {
  const rects = await readRectsTogether(first, second);
  if (!rects) return;
  const firstBox = rects.first;
  const secondBox = rects.second;

  const epsilon = 1;
  const separated =
    firstBox.x + firstBox.width <= secondBox.x + epsilon ||
    secondBox.x + secondBox.width <= firstBox.x + epsilon ||
    firstBox.y + firstBox.height <= secondBox.y + epsilon ||
    secondBox.y + secondBox.height <= firstBox.y + epsilon;

  expect(separated).toBe(true);
}

test.describe('Layout and Navigation Tests', () => {
  // Run tests serially to avoid mock server contention when using tenant-isolated data
  test.describe.configure({ mode: 'serial' });
  // Increase timeout for tests that use mock server
  test.setTimeout(60000);

  test('Simplified task-centric layout renders correctly', async ({ page }) => {
    await page.goto('/');

    // Wait for header to be rendered by client-side JavaScript
    await page.waitForFunction(() => !!document.querySelector('header'), { timeout: 20000 });

    // Check header is present and correct
    await expect(page.locator('h1')).toContainText('Agent Harbor');

    // Check main content structure
    await expect(page.locator('.flex.flex-col.h-screen')).toBeVisible();

    // Check task feed area exists
    await expect(page.locator('.flex-1.overflow-y-auto')).toBeVisible();

    // Check footer exists
    await expect(page.locator('footer')).toBeVisible();

    // Check that Agent Harbor logo is visible
    await expect(page.locator('img[alt="Agent Harbor Logo"]')).toBeVisible();
  });

  test('Header contains correct branding and navigation', async ({ page }) => {
    await page.goto('/');

    // Wait for client-side JavaScript to load and execute
    await page.waitForFunction(() => !!document.querySelector('header h1'), { timeout: 20000 });

    // Check Agent Harbor title
    const title = page.locator('h1');
    await expect(title).toContainText('Agent Harbor');
    await expect(title).toBeVisible();

    // Check navigation links exist (only Settings link in current design)
    await expect(page.locator('nav')).toContainText('Settings');

    // Check that the logo is present
    await expect(page.locator('img[alt="Agent Harbor Logo"]')).toBeVisible();
  });

  test('Task feed loads and displays content', async ({ page }) => {
    await page.goto('/');

    // Wait for client-side JavaScript to load and execute
    await page.waitForFunction(() => !!document.querySelector('header h1'), { timeout: 20000 });

    // Check that the task feed header is visible (now a span with "Existing tasks" text)
    await expect(page.locator('span:has-text("Existing tasks")')).toBeVisible();

    // Wait a moment for content to load
    await page.waitForTimeout(2000);

    // Should show task cards (sessions and/or drafts)
    // In the simplified design, there are no global filters - just the task feed
    const taskCards = page.locator('[data-testid="task-card"]');
    const draftCards = page.locator('[data-testid="draft-task-card"]');

    // Should have at least draft cards (always visible) and possibly session cards
    const totalCards = (await taskCards.count()) + (await draftCards.count());
    expect(totalCards).toBeGreaterThan(0);
  });

  test('Draft task cards are always visible at bottom', async ({ page }) => {
    await page.goto('/');

    // Wait for client-side JavaScript to load and execute
    await page.waitForFunction(
      () => {
        const app = document.getElementById('app');
        return app && app.innerHTML && app.innerHTML.includes('Agent Harbor');
      },
      { timeout: 15000 },
    );

    // Wait for draft card to load from API (with proper wait, not fixed timeout)
    const draftCard = page.locator('[data-testid="draft-task-card"]').first();
    await expect(draftCard).toBeVisible({ timeout: 10000 });

    // Check that it has the expected form elements
    await expect(draftCard.locator('textarea')).toBeVisible();
    await expect(draftCard.locator('button').filter({ hasText: 'Go' })).toBeVisible();
  });

  test('Layout is responsive and adapts to different screen sizes', async ({ page }) => {
    await page.goto('/');

    // Wait for client-side JavaScript to load and execute
    await page.waitForFunction(() => !!document.querySelector('header'), { timeout: 20000 });

    // Test desktop layout
    await page.setViewportSize({ width: 1200, height: 800 });
    await expect(page.locator('.flex.flex-col.h-screen')).toBeVisible();

    // Test mobile layout
    await page.setViewportSize({ width: 375, height: 667 });
    await expect(page.locator('.flex.flex-col.h-screen')).toBeVisible();

    // Wait for draft card to load from API and verify it's visible on mobile
    const draftCard = page.locator('[data-testid="draft-task-card"]').first();
    await expect(draftCard).toBeVisible({ timeout: 10000 });
  });

  test('Session cards are displayed in task feed', async ({ page }) => {
    await page.goto('/');

    // Wait for client-side JavaScript to load and execute
    await page.waitForFunction(() => !!document.querySelector('header'), { timeout: 20000 });

    // Wait for sessions to load
    await page.waitForTimeout(2000);

    // Check that session cards are displayed (using data-testid for robustness)
    const sessionCards = page.locator('[data-testid="task-card"]');
    const draftCard = page.locator('[data-testid="draft-task-card"]').first();

    // Should have at least the draft card
    await expect(draftCard).toBeVisible();

    // If there are session cards (beyond the draft card), they should be visible
    const totalCards = await sessionCards.count();
    if (totalCards > 1) {
      // There are session cards - they should be displayed properly
      const firstSessionCard = sessionCards.first();
      await expect(firstSessionCard).toBeVisible();
    }
  });

  test('Task details page navigation works correctly', async ({ page }) => {
    // Set up mock data so there's a session to view
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('task-details-nav');
    await context.setSessionsState([
      {
        id: 'nav-session-1',
        status: 'running',
        prompt: 'Test task for navigation',
      },
    ]);

    // Navigate to task details page with retry for mock server rate limiting
    await context.gotoWithMockData(page, '/tasks/nav-session-1', '[data-testid="task-details"]');

    await context.cleanup();
  });

  test('Task details page displays session content correctly', async ({ page }) => {
    // Set up mock data so there's a session to view
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('task-details-content');
    await context.setSessionsState([
      {
        id: 'content-session-1',
        status: 'running',
        prompt: 'Test task for content display',
      },
    ]);

    // Navigate to task details page with retry for mock server rate limiting
    await context.gotoWithMockData(
      page,
      '/tasks/content-session-1',
      '[data-testid="task-details"]',
    );

    // Verify key sections are present via the shared TaskDetailsShell contract.
    await expect(page.getByTestId('task-details-task-list-panel')).toBeVisible({
      timeout: 10000,
    });
    await expect(page.getByTestId('task-details-activity-panel')).toBeVisible({
      timeout: 10000,
    });
    await expect(page.getByTestId('task-details-files-panel')).toBeVisible({
      timeout: 10000,
    });
    await expect(page.getByRole('heading', { name: 'Modified Files' })).toBeVisible({
      timeout: 10000,
    });

    await context.cleanup();
  });

  test('Task details header keeps long VM session controls from overlapping', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('task-details-header-overlap');
    const defaultContext = new TestContext(
      getMockApiBaseUrl(),
      '00000000-0000-0000-0000-000000000000',
    );
    const managerId = 'header-overlap-manager';
    const childA =
      'vm-session-ah-agent-7a02a8861fa144c9b4ae5b8f22c7c65e-df689ca3-accd-48ad-888a-2c03134edb73';
    const childB =
      'vm-session-ah-agent-e8f52cf70294416bbbfd51a25e8da355-a5ab8818-3b86-4974-abd2-37b92fadc91c';
    const sessions = [
      {
        id: managerId,
        status: 'running',
        prompt: 'ah review manager for constrained task details header',
        workspace: { snapshotProvider: 'remote-vm', mountPath: '/workspace/agent-harbor' },
      },
      {
        id: childA,
        status: 'running',
        prompt: 'ah review security-execution-boundaries reviewer',
        parentSessionIds: [managerId],
        workspace: { snapshotProvider: 'vm', mountPath: '/home/agent/agent-harbor' },
      },
      {
        id: childB,
        status: 'running',
        prompt: 'ah review security-lifecycle reviewer',
        parentSessionIds: [managerId],
        workspace: { snapshotProvider: 'vm', mountPath: '/home/agent/agent-harbor' },
      },
    ];

    await page.setViewportSize({ width: 960, height: 800 });
    await context.setSessionsState(sessions);
    await defaultContext.setSessionsState(sessions);

    try {
      await context.gotoWithMockData(page, `/tasks/${managerId}`, '[data-testid="task-details"]');

      const header = page.getByTestId('task-details-header');
      const breadcrumbs = page.getByTestId('session-breadcrumbs');
      const sessionSelector = page.getByTestId('task-details-session-selector');
      const headerControls = page.getByTestId('task-details-header-controls');
      const openIdeControl = page.getByTestId('open-ide-control');
      const exportActions = page.getByTestId('conversation-export-actions');
      const semanticSearchToggle = page.getByTestId('semantic-search-toggle');
      const rightToggle = page.getByTestId('task-details-right-sidebar-toggle');

      await expect(header).toBeVisible();
      await expect(breadcrumbs).toBeVisible();
      await expect(sessionSelector).toBeVisible();
      await expect(headerControls).toBeVisible();
      await expect(openIdeControl).toBeVisible();
      await expect(exportActions).toBeVisible();
      await expect(semanticSearchToggle).toBeVisible();
      await expect(rightToggle).toBeVisible();

      await expectLocatorInside(header, breadcrumbs);
      await expectLocatorInside(header, sessionSelector);
      await expectLocatorInside(header, headerControls);
      await expectLocatorInside(header, openIdeControl);
      await expectLocatorInside(header, exportActions);
      await expectLocatorInside(header, semanticSearchToggle);
      await expectLocatorInside(header, rightToggle);

      await expectLocatorsDoNotOverlap(breadcrumbs, sessionSelector);
      await expectLocatorsDoNotOverlap(sessionSelector, openIdeControl);
      await expectLocatorsDoNotOverlap(openIdeControl, exportActions);
      await expectLocatorsDoNotOverlap(exportActions, semanticSearchToggle);
      await expectLocatorsDoNotOverlap(semanticSearchToggle, rightToggle);
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });

  test('Navigation maintains browser history correctly', async ({ page }) => {
    // Set up mock data so there's a session to view
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('task-details-history');
    await context.setSessionsState([
      {
        id: 'history-session-1',
        status: 'running',
        prompt: 'Test task for history navigation',
      },
    ]);

    // Start on the main page with proper mock data isolation
    await context.gotoWithMockData(page);

    // Navigate to task details page with retry for mock server rate limiting
    await context.gotoWithMockData(
      page,
      '/tasks/history-session-1',
      '[data-testid="task-details"]',
    );

    // Use browser back navigation
    await page.goBack();

    // Verify we're back on the main page (task feed should be visible)
    await expect(page.locator('[data-testid="task-feed"]')).toBeVisible({ timeout: 15000 });

    await context.cleanup();
  });

  test('Content loads properly with draft tasks always visible', async ({ page }) => {
    await page.goto('/');

    // Wait for client-side JavaScript to load and execute
    await page.waitForFunction(() => !!document.querySelector('header'), { timeout: 20000 });

    // Wait for content to load
    await page.waitForTimeout(2000);

    // Draft task card should always be visible (use data-testid)
    const draftCard = page.locator('[data-testid="draft-task-card"]').first();
    await expect(draftCard).toBeVisible();

    // Task feed header should be visible (now a span with "Existing tasks" text)
    await expect(page.locator('span:has-text("Existing tasks")')).toBeVisible();
  });

  test('Session cards display status information', async ({ page }) => {
    await page.goto('/');

    // Wait for client-side JavaScript to load and execute
    await page.waitForFunction(() => !!document.querySelector('header'), { timeout: 20000 });

    // Wait for sessions to load
    await page.waitForTimeout(2000);

    // Find session cards (excluding draft cards) - dark theme uses bg-[#0d1117]
    const sessionCards = page.locator('[data-testid="task-card"]');

    if (await sessionCards.first().isVisible()) {
      // Check that session cards are displayed properly
      const firstCard = sessionCards.first();
      await expect(firstCard).toBeVisible();

      // Cards should have some text content
      const cardText = await firstCard.textContent();
      expect(cardText && cardText.length > 0).toBe(true);
    }
  });

  test('Status filter works correctly', async ({ page }) => {
    await page.goto('/');

    // Wait for client-side JavaScript to load and execute
    await page.waitForFunction(
      () => {
        const app = document.getElementById('app');
        return app && app.innerHTML && app.innerHTML.includes('Agent Harbor');
      },
      { timeout: 15000 },
    );

    // Check that status filter select is present (use specific ID to avoid Tom Select selects)
    const statusFilter = page.locator('#status-filter');
    await expect(statusFilter).toBeVisible();

    // Check that it has expected options (scope to status filter)
    await expect(statusFilter.locator('option[value=""]')).toContainText('All Sessions');
    await expect(statusFilter.locator('option[value="running"]')).toContainText('Running');
    await expect(statusFilter.locator('option[value="completed"]')).toContainText('Completed');

    // Apply filter and verify only matching sessions are displayed
    await statusFilter.selectOption('running');
    await page.waitForTimeout(300);

    const statusLabels = await page
      .locator('[data-testid="task-card"] span[aria-label^="Status:"]')
      .evaluateAll(elements => elements.map(el => el.getAttribute('aria-label') || ''));

    if (statusLabels.length > 0) {
      for (const label of statusLabels) {
        expect(label.toLowerCase()).toContain('running');
      }
    }

    // Reset filter to show all sessions again
    await statusFilter.selectOption('');
  });
});
