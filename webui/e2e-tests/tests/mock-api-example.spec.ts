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
    await context.gotoWithMockData(page);

    // ========== ASSERT ==========
    const sessionCard = page.locator('[data-testid="task-card"]').first();

    // Verify session card is visible
    await expect(sessionCard).toBeVisible();

    // Verify prompt text
    await expect(sessionCard).toContainText('Implement user authentication feature');

    // Verify status indicator - current UI uses aria-label for status instead of text badge
    // For running sessions, a pulsing indicator with aria-label is shown
    await expect(sessionCard.locator('[aria-label="Status: running"]')).toHaveCount(1);

    // Verify metadata (repo, branch, agent)
    // Note: agent type 'opencode-local' is mapped to 'Opencode' by the mock server
    // to match the Rust AgentSoftware enum
    // The UI shows just the repo name, not the full org/repo path
    await expect(sessionCard).toContainText('test-repo');
    await expect(sessionCard).toContainText('feature/auth');
    await expect(sessionCard).toContainText('Opencode');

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
    await context.gotoWithMockData(page);

    // ========== ASSERT ==========
    const cards = page.locator('[data-testid="task-card"]');
    await expect(cards).toHaveCount(3);

    // Verify each status appears via aria-labels
    // Current UI uses status indicators with aria-label instead of text badges
    await expect(page.locator('[aria-label="Status: running"]')).toBeVisible();
    await expect(page.locator('[aria-label="Status: completed"]')).toBeVisible();
    await expect(page.locator('[aria-label="Status: paused"]')).toBeVisible();

    // ========== CLEANUP ==========
    await context.cleanup();
  });

  // TODO: The mock server's /api/v1/drafts endpoint is a placeholder that returns empty.
  // Once the drafts handler is updated to read from mock state (like sessions do),
  // this test can be re-enabled. For now, drafts are stored in localStorage via LiveStore.
  test.skip('displays draft cards and sessions together', async ({ page }) => {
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
    await page.goto(`/dashboard?${new URLSearchParams(context.getQueryParams())}`);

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

    await page.goto(`/dashboard?${new URLSearchParams(context.getQueryParams())}`);
    // Scope the assertion to THIS test's own session card by data-task-id.
    // list_sessions_for_tenant intentionally returns URL-tenant sessions +
    // default-tenant sessions in SingleUser mode (so POST /tasks tests still
    // see their sessions), which means other in-flight tests that hit
    // POST /tasks leak session cards into this render. The seeded session
    // id is unique, so target it explicitly instead of asserting on the
    // whole task-card list, which is not strict-mode-safe under leakage.
    await expect(page.locator('[data-testid="task-card"][data-task-id="session-a"]')).toContainText(
      'Parallel Test A',
    );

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

    await page.goto(`/dashboard?${new URLSearchParams(context.getQueryParams())}`);
    // See "test A" above — scope by data-task-id to survive default-tenant
    // session leakage under parallel execution.
    await expect(page.locator('[data-testid="task-card"][data-task-id="session-b"]')).toContainText(
      'Parallel Test B',
    );

    await context.cleanup();
  });
});
