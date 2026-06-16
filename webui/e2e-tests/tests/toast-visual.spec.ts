/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M8: Toast Visual Appearance Tests (Playwright E2E)
 *
 * This file tests toast visual appearance and integration with the UI.
 * For toast queue logic tests (add, remove, auto-dismiss, FIFO ordering),
 * see unit tests in: webui/app/src/components/ui/__tests__/toast-queue.test.ts
 *
 * Test Split Strategy:
 * - Unit Tests (toast-queue.test.ts): Toast queue state management, timing, ordering
 * - E2E Tests (this file): Visual appearance, styling, positioning, accessibility
 *
 * This file verifies:
 * - Toast visual styling (colors, borders, icons)
 * - Toast positioning (top-right corner)
 * - Toast accessibility (ARIA attributes, screen reader support)
 * - Toast integration with real user interactions
 *
 * Mock setup:
 * Every test seeds a single running session via MockServerClient so the
 * dashboard renders a task-card with a Stop / Cancel button. The Stop and
 * Cancel API endpoints are intercepted at the browser level via
 * `page.route()` and forced to return 500 — that's the trigger that makes
 * the UI display the error toast each test inspects.
 */

import { test, expect } from '@playwright/test';
import { MockServerClient, TestContext } from '../test-helpers/mock-server';

test.describe('Toast Visual Appearance', () => {
  let context: TestContext;

  test.beforeEach(async ({ page }) => {
    const mockServer = new MockServerClient();
    context = mockServer.createTestContext('toast-visual');

    await context.setSessionsState([
      {
        id: 'toast-session-1',
        status: 'running',
        prompt: 'Session that the toast tests will try (and fail) to stop',
      },
    ]);

    // Force the stop + cancel API calls to fail so the UI surfaces the
    // error toast each test is inspecting. The mock_server's real
    // handlers would otherwise succeed and no toast would appear.
    await page.route('**/api/v1/sessions/*/stop', async route => {
      await route.fulfill({
        status: 500,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'Simulated stop failure' }),
      });
    });
    await page.route('**/api/v1/sessions/*', async route => {
      if (route.request().method() === 'DELETE') {
        await route.fulfill({
          status: 500,
          contentType: 'application/json',
          body: JSON.stringify({ error: 'Simulated cancel failure' }),
        });
      } else {
        await route.fallback();
      }
    });

    await context.gotoWithMockData(page, '/', '[data-testid="task-card"]');
  });

  test.afterEach(async () => {
    await context.cleanup();
  });

  test('should display error toast for failed session stop', async ({ page }) => {
    // Find a running session and click the stop button
    const stopButton = page
      .locator('[data-testid="task-card"]')
      .first()
      .locator('button:has-text("Stop")')
      .first();
    await stopButton.click();

    // Check that an error toast appears
    const toast = page.locator('[data-toast]').filter({ hasText: 'Failed to stop session' });
    await expect(toast).toBeVisible();

    // Toast should have error styling (red background)
    await expect(toast).toHaveClass(/bg-red-100/);

    // Toast should auto-dismiss after 5 seconds
    await expect(toast).toBeHidden({ timeout: 6000 });
  });

  test('should display error toast for failed session cancel', async ({ page }) => {
    // Find a session and click the cancel button, then confirm
    const cancelButton = page
      .locator('[data-testid="task-card"]')
      .first()
      .locator('button:has-text("Cancel")')
      .first();

    // Mock the confirm dialog to return true
    page.on('dialog', async dialog => {
      expect(dialog.type()).toBe('confirm');
      await dialog.accept();
    });

    await cancelButton.click();

    // Check that an error toast appears
    const toast = page.locator('[data-toast]').filter({ hasText: 'Failed to cancel session' });
    await expect(toast).toBeVisible();

    // Toast should have error styling
    await expect(toast).toHaveClass(/bg-red-100/);
  });

  test('should allow manual dismissal of toasts', { tag: '@accessibility' }, async ({ page }) => {
    // Trigger an error by clicking stop on a session
    const stopButton = page
      .locator('[data-testid="task-card"]')
      .first()
      .locator('button:has-text("Stop")')
      .first();
    await stopButton.click();

    // Wait for toast to appear
    const toast = page.locator('[data-toast]').filter({ hasText: 'Failed to stop session' });
    await expect(toast).toBeVisible();

    // Click the dismiss button (×)
    const dismissButton = toast.locator('button[aria-label="Dismiss notification"]');
    await dismissButton.click();

    // Toast should disappear immediately
    await expect(toast).toBeHidden();
  });

  test('should display toasts in top-right corner', async ({ page }) => {
    // Trigger an error
    const stopButton = page
      .locator('[data-testid="task-card"]')
      .first()
      .locator('button:has-text("Stop")')
      .first();
    await stopButton.click();

    // Check toast positioning
    const toastContainer = page.locator('[aria-label="Notifications"]');
    await expect(toastContainer).toHaveClass(/fixed/);
    await expect(toastContainer).toHaveClass(/top-4/);
    await expect(toastContainer).toHaveClass(/right-4/);
  });

  test('should announce toasts to screen readers', { tag: '@accessibility' }, async ({ page }) => {
    // Trigger an error
    const stopButton = page
      .locator('[data-testid="task-card"]')
      .first()
      .locator('button:has-text("Stop")')
      .first();
    await stopButton.click();

    // Check that toast has proper ARIA attributes
    const toast = page.locator('[data-toast]').filter({ hasText: 'Failed to stop session' });
    await expect(toast).toHaveAttribute('role', 'alert');
    await expect(toast).toHaveAttribute('aria-live', 'assertive');
  });
});
