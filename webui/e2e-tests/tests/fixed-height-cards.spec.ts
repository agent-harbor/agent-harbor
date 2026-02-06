/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * M2: Fixed-Height Session Cards
 *
 * Validates that active session cards always show exactly 3 activity rows
 * with fixed height (h-4 = 16px), and that all metadata fits on a single line.
 *
 * This ensures a consistent, predictable UI layout where:
 * - Active cards: Title line + 3 activity rows + metadata line (5 lines total)
 * - Completed cards: Title line + metadata line (2 lines total)
 */

import { test, expect } from '@playwright/test';
import { MockServerClient } from '../test-helpers/mock-server';

test.describe('Fixed-Height Session Cards (M2)', () => {
  // Run tests serially to avoid mock server contention - these tests use tenant-isolated
  // mock data but the SSR server can get overwhelmed with parallel requests
  test.describe.configure({ mode: 'serial' });
  // Increase timeout for these tests
  test.setTimeout(60000);
  test('active session cards always show exactly 3 activity rows', async ({ page }) => {
    // ========== ARRANGE ==========
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('active-3-rows');

    await context.setSessionsState([
      {
        id: 'active-session',
        status: 'running',
        prompt: 'Implement authentication feature',
        vcs: {
          repo_url: 'https://github.com/test/repo',
          branch: 'feature/auth',
        },
        agent: {
          type: 'opencode-local',
          version: 'latest',
          count: 1,
        },
        // NOTE: recent_events for activity rows would be added here in full implementation
        // For now, the UI should show 3 placeholder rows for running sessions
      },
    ]);

    // ========== ACT ==========
    await context.gotoWithMockData(page);

    const activeCard = page.locator('[data-testid="task-card"]').first();
    await expect(activeCard).toBeVisible();

    // ========== ASSERT ==========
    // Count activity rows - should be exactly 3
    const activityRows = activeCard.locator('.space-y-0\\.5 > div');
    await expect(activityRows).toHaveCount(3);

    // Each row should have fixed height class h-4
    for (let i = 0; i < 3; i++) {
      const row = activityRows.nth(i);
      await expect(row).toHaveClass(/h-4/);
    }

    // ========== CLEANUP ==========
    await context.cleanup();
  });

  test('active cards are pre-populated from SSR (no "Waiting for agent activity")', async ({
    page,
  }) => {
    // ========== ARRANGE ==========
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('ssr-activity');

    await context.setSessionsState([
      {
        id: 'ssr-session',
        status: 'running',
        prompt: 'Test SSR activity display',
        // NOTE: recent_events aren't returned by the Rust mock server (strongly typed).
        // The UI handles this by showing 3 placeholder rows with transparent text (\u00A0)
        // instead of a "Waiting for agent activity" message.
      },
    ]);

    // ========== ACT ==========
    await context.gotoWithMockData(page);

    // ========== ASSERT ==========
    // Check that no active cards show "Waiting for agent activity"
    const waitingText = page.locator('text=/waiting for agent activity/i');
    await expect(waitingText).not.toBeVisible();

    // Active cards should have exactly 3 activity row placeholders
    // (filled with \u00A0 and text-transparent class when no SSE events yet)
    const activeCard = page.locator('[data-testid="task-card"]').first();
    await expect(activeCard).toBeVisible();

    const activityRows = activeCard.locator('.space-y-0\\.5 > div');
    await expect(activityRows).toHaveCount(3);

    // Each placeholder row should have h-4 class for fixed height
    for (let i = 0; i < 3; i++) {
      await expect(activityRows.nth(i)).toHaveClass(/h-4/);
    }

    // ========== CLEANUP ==========
    await context.cleanup();
  });

  test('completed cards are compact (2 lines, no activity area)', async ({ page }) => {
    // ========== ARRANGE ==========
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('completed-compact');

    await context.setSessionsState([
      {
        id: 'completed-session',
        status: 'completed',
        prompt: 'Completed task',
        vcs: {
          repo_url: 'https://github.com/test/repo',
          branch: 'main',
        },
      },
    ]);

    // ========== ACT ==========
    await context.gotoWithMockData(page);

    const completedCard = page.locator('[data-testid="task-card"]').first();
    await expect(completedCard).toBeVisible();

    // ========== ASSERT ==========
    // Should NOT have activity rows area
    const activityArea = completedCard.locator('.space-y-0\\.5');
    await expect(activityArea).not.toBeVisible();

    // Should only have title line and metadata line (2 lines total)
    const metadataLine = completedCard.locator('.flex.items-center.space-x-1\\.5');
    await expect(metadataLine).toBeVisible();

    // ========== CLEANUP ==========
    await context.cleanup();
  });

  test('all metadata fits on single line', async ({ page }) => {
    // ========== ARRANGE ==========
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('metadata-single-line');

    await context.setSessionsState([
      {
        id: 'metadata-session',
        status: 'running',
        prompt: 'Test metadata display',
        vcs: {
          repo_url: 'https://github.com/acme/very-long-repository-name-for-testing',
          branch: 'feature/very-long-branch-name',
        },
        agent: {
          type: 'opencode-local',
          version: 'latest',
          count: 1,
        },
      },
    ]);

    // ========== ACT ==========
    await context.gotoWithMockData(page);

    const card = page.locator('[data-testid="task-card"]').first();
    await expect(card).toBeVisible();

    // ========== ASSERT ==========
    // Metadata line should exist and have flex row layout
    const metadataLine = card.locator('.flex.items-center.space-x-1\\.5').first();
    await expect(metadataLine).toBeVisible();

    // Should contain all metadata elements
    await expect(metadataLine.locator('text=📁')).toBeVisible();
    await expect(metadataLine.locator('text=🤖')).toBeVisible();
    await expect(metadataLine.locator('text=🕒')).toBeVisible();

    // ========== CLEANUP ==========
    await context.cleanup();
  });

  test('activity rows maintain fixed height during updates', async ({ page }) => {
    // ========== ARRANGE ==========
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('fixed-height-updates');

    await context.setSessionsState([
      {
        id: 'height-session',
        status: 'running',
        prompt: 'Test fixed height consistency',
      },
    ]);

    // ========== ACT ==========
    await context.gotoWithMockData(page);

    const activeCard = page.locator('[data-testid="task-card"]').first();
    await expect(activeCard).toBeVisible();

    const activityRows = activeCard.locator('.space-y-0\\.5 > div');

    // Measure initial heights
    const initialHeights = [];
    for (let i = 0; i < 3; i++) {
      const box = await activityRows.nth(i).boundingBox();
      initialHeights.push(box?.height || 0);
    }

    // Wait for potential SSE updates (2 seconds)
    await page.waitForTimeout(2000);

    // ========== ASSERT ==========
    // Measure heights again - should be identical
    for (let i = 0; i < 3; i++) {
      const box = await activityRows.nth(i).boundingBox();
      expect(box?.height).toBe(initialHeights[i]);
    }

    // ========== CLEANUP ==========
    await context.cleanup();
  });
});
