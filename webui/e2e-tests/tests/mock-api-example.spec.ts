/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Example E2E Test using Mock Control API
 *
 * Demonstrates the AAA (Arrange-Act-Assert) pattern with isolated test contexts.
 */

import { test, expect } from '@playwright/test';
import { MockServerClient } from '../test-helpers/mock-server';

test.describe('Mock API Example Tests', () => {
  test('displays running session with proper metadata', async ({ page }) => {
    // ========== ARRANGE ==========
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('running-session-metadata');

    // Set up test data: one running session with full metadata
    await context.setSessionsState([
      {
        id: 'test-session-1',
        status: 'running',
        prompt: 'Implement user authentication feature',
        vcs: {
          repo_url: 'https://github.com/test-org/test-repo',
          branch: 'feature/auth',
        },
        agent: {
          type: 'opencode-local',
          version: 'latest',
          count: 1,
        },
        // Note: recent_events would be added here in full implementation
      },
    ]);

    // ========== ACT ==========
    // Navigate to page with tenant context
    const params = context.getQueryParams();
    await page.goto(`/?${new URLSearchParams(params)}`);

    // Wait for content to load
    await page.waitForSelector('[data-testid="task-card"]', { timeout: 5000 });

    // ========== ASSERT ==========
    const sessionCard = page.locator('[data-testid="task-card"]').first();

    // Verify session card is visible
    await expect(sessionCard).toBeVisible();

    // Verify prompt text
    await expect(sessionCard).toContainText('Implement user authentication feature');

    // Verify status badge
    await expect(sessionCard.locator('[data-testid="status-badge"]')).toContainText('running');

    // Verify metadata (repo, branch, agent)
    await expect(sessionCard).toContainText('test-org/test-repo');
    await expect(sessionCard).toContainText('feature/auth');
    await expect(sessionCard).toContainText('opencode-local');

    // ========== CLEANUP ==========
    await context.cleanup();
  });

  test('displays multiple sessions with different statuses', async ({ page }) => {
    // ========== ARRANGE ==========
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('multiple-sessions');

    await context.setSessionsState([
      {
        id: 'session-running',
        status: 'running',
        prompt: 'Task A - Running',
      },
      {
        id: 'session-completed',
        status: 'completed',
        prompt: 'Task B - Completed',
      },
      {
        id: 'session-paused',
        status: 'paused',
        prompt: 'Task C - Paused',
      },
    ]);

    // ========== ACT ==========
    await page.goto(`/?${new URLSearchParams(context.getQueryParams())}`);
    await page.waitForSelector('[data-testid="task-card"]', { timeout: 5000 });

    // ========== ASSERT ==========
    const cards = page.locator('[data-testid="task-card"]');
    await expect(cards).toHaveCount(3);

    // Verify each status appears
    await expect(page.locator('[data-testid="status-badge"]:text("running")')).toBeVisible();
    await expect(page.locator('[data-testid="status-badge"]:text("completed")')).toBeVisible();
    await expect(page.locator('[data-testid="status-badge"]:text("paused")')).toBeVisible();

    // ========== CLEANUP ==========
    await context.cleanup();
  });

  test('displays draft cards and sessions together', async ({ page }) => {
    // ========== ARRANGE ==========
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('drafts-and-sessions');

    await context.setDraftsState([
      {
        id: 'draft-1',
        prompt: 'Draft task to be launched',
        agents: ['opencode-local'],
      },
    ]);

    await context.setSessionsState([
      {
        id: 'session-1',
        status: 'running',
        prompt: 'Active task',
      },
    ]);

    // ========== ACT ==========
    await page.goto(`/?${new URLSearchParams(context.getQueryParams())}`);

    // ========== ASSERT ==========
    // Check draft card exists
    const draftCard = page.locator('[data-testid="draft-task-card"]').first();
    await expect(draftCard).toBeVisible();
    await expect(draftCard).toContainText('Draft task to be launched');

    // Check session card exists
    const sessionCard = page.locator('[data-testid="task-card"]').first();
    await expect(sessionCard).toBeVisible();
    await expect(sessionCard).toContainText('Active task');

    // ========== CLEANUP ==========
    await context.cleanup();
  });
});

// Parallel execution example
test.describe.parallel('Parallel Test Execution', () => {
  test('test A - runs in parallel with test B', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('parallel-a');

    await context.setSessionsState([
      {
        id: 'session-a',
        prompt: 'Parallel Test A',
      },
    ]);

    await page.goto(`/?${new URLSearchParams(context.getQueryParams())}`);
    await expect(page.locator('[data-testid="task-card"]')).toContainText('Parallel Test A');

    await context.cleanup();
  });

  test('test B - runs in parallel with test A', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('parallel-b');

    await context.setSessionsState([
      {
        id: 'session-b',
        prompt: 'Parallel Test B',
      },
    ]);

    await page.goto(`/?${new URLSearchParams(context.getQueryParams())}`);
    await expect(page.locator('[data-testid="task-card"]')).toContainText('Parallel Test B');

    await context.cleanup();
  });
});
