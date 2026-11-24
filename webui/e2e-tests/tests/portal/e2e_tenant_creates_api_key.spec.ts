/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * E2E Test: Tenant Creates API Key
 *
 * Tests the complete flow of a tenant user creating a new API key:
 * 1. Navigate to portal dashboard
 * 2. Go to API keys page
 * 3. Click "Create Key" button
 * 4. Fill in key details
 * 5. Submit the form
 * 6. Verify key is created and displayed once
 * 7. Verify key appears in the list after dismissing
 */

import { test, expect, Page } from '@playwright/test';
import { installClipboardSpy } from '../../test-helpers/clipboard';

// These tests drive the real Portal API backend (platform/crates/ah-admin-api's portal
// router), which start-servers.sh boots alongside the mock REST API.
test.describe('Tenant Creates API Key', () => {
  // Use serial mode to avoid test interference
  test.describe.configure({ mode: 'serial' });

  // Increase timeout for portal UI tests
  test.setTimeout(60000);

  /**
   * Helper to navigate to portal dashboard.
   */
  async function navigateToPortal(page: Page) {
    await page.goto('/portal');
    await page.waitForLoadState('networkidle');
  }

  /**
   * Helper to wait for loading indicators to disappear.
   */
  async function _waitForLoading(page: Page) {
    await page.waitForFunction(
      () => {
        const spinners = document.querySelectorAll('[class*="animate-spin"]');
        return spinners.length === 0;
      },
      { timeout: 10000 },
    );
  }

  test('should display portal dashboard', async ({ page }) => {
    await navigateToPortal(page);

    // Verify portal dashboard elements are visible.
    //
    // The heading, not `text=Dashboard`: the sidebar nav link carries the same
    // label, so the bare text locator resolves to two elements.
    await expect(page.locator('h1:has-text("Dashboard")')).toBeVisible();
    await expect(page.locator('text=Welcome to your Agent Harbor tenant portal')).toBeVisible();
  });

  test('should navigate to API keys page', async ({ page }) => {
    await navigateToPortal(page);

    // Click on API Keys in the sidebar
    await page.click('a[href="/portal/api-keys"]');
    await page.waitForURL('/portal/api-keys');

    // Verify API keys page is displayed
    await expect(page.locator('h1:has-text("API Keys")')).toBeVisible();
    await expect(page.locator('text=Manage your API keys for programmatic access')).toBeVisible();
  });

  test('should show create key button', async ({ page }) => {
    await page.goto('/portal/api-keys');
    await page.waitForLoadState('networkidle');

    // Verify create button is visible
    await expect(page.locator('button:has-text("Create Key")')).toBeVisible();
  });

  test('should open create key modal', async ({ page }) => {
    await page.goto('/portal/api-keys');
    await page.waitForLoadState('networkidle');

    // Click create button
    await page.click('button:has-text("Create Key")');

    // Verify modal is displayed
    await expect(page.locator('h3:has-text("Create New API Key")')).toBeVisible();
    await expect(page.locator('input[placeholder="e.g., Production API"]')).toBeVisible();
    await expect(page.locator('input[type="datetime-local"]')).toBeVisible();
  });

  test('should cancel create key modal', async ({ page }) => {
    await page.goto('/portal/api-keys');
    await page.waitForLoadState('networkidle');

    // Open modal
    await page.click('button:has-text("Create Key")');
    await expect(page.locator('h3:has-text("Create New API Key")')).toBeVisible();

    // Click cancel
    await page.click('button:has-text("Cancel")');

    // Verify modal is closed
    await expect(page.locator('h3:has-text("Create New API Key")')).not.toBeVisible();
  });

  test('should fill in key description', async ({ page }) => {
    await page.goto('/portal/api-keys');
    await page.waitForLoadState('networkidle');

    // Open modal
    await page.click('button:has-text("Create Key")');

    // Fill in description
    const descriptionInput = page.locator('input[placeholder="e.g., Production API"]');
    await descriptionInput.fill('My Test API Key');

    // Verify input value
    await expect(descriptionInput).toHaveValue('My Test API Key');
  });

  test('should create API key successfully', async ({ page }) => {
    await page.goto('/portal/api-keys');
    await page.waitForLoadState('networkidle');

    // Open modal
    await page.click('button:has-text("Create Key")');

    // Fill in description
    await page.fill('input[placeholder="e.g., Production API"]', 'Test Key for E2E');

    // Submit the form
    await page.click('button[type="submit"]:has-text("Create Key")');

    // Wait for success modal
    await expect(page.locator('h3:has-text("API Key Created")')).toBeVisible({ timeout: 10000 });

    // Verify key is displayed
    await expect(page.locator('text=Copy this key now')).toBeVisible();

    // Verify copy button is present
    await expect(page.locator('button:has-text("Copy")')).toBeVisible();
  });

  test('should copy API key to clipboard', async ({ page }) => {
    // Record clipboard writes instead of granting clipboard permissions:
    // `grantPermissions(['clipboard-read', ...])` is Chromium-only and throws
    // on Firefox, which is what macOS runs. See test-helpers/clipboard.ts.
    const clipboard = await installClipboardSpy(page);
    await page.goto('/portal/api-keys');
    await page.waitForLoadState('networkidle');

    // Open modal and create key
    await page.click('button:has-text("Create Key")');
    await page.fill('input[placeholder="e.g., Production API"]', 'Clipboard Test');
    await page.click('button[type="submit"]:has-text("Create Key")');

    // Wait for success modal
    await expect(page.locator('h3:has-text("API Key Created")')).toBeVisible({ timeout: 10000 });

    // The plaintext key is returned exactly once, at create time.
    const shownKey = await page.locator('input[readonly]').inputValue();
    expect(shownKey).toMatch(/^ah_/);

    // Click copy button
    await page.click('button:has-text("Copy")');

    // Verify copied state
    await expect(page.locator('button:has-text("Copied!")')).toBeVisible();

    // ...and that the *correct* value reached the clipboard. Asserting only the
    // "Copied!" label would pass even if the copy path wrote the wrong key.
    expect(await clipboard.lastWrite()).toBe(shownKey);
  });

  test('should show warning when dismissing without copying', async ({ page }) => {
    await page.goto('/portal/api-keys');
    await page.waitForLoadState('networkidle');

    // Create a key
    await page.click('button:has-text("Create Key")');
    await page.fill('input[placeholder="e.g., Production API"]', 'Dismiss Test');
    await page.click('button[type="submit"]:has-text("Create Key")');

    // Wait for success modal
    await expect(page.locator('h3:has-text("API Key Created")')).toBeVisible({ timeout: 10000 });

    // Try to dismiss without copying - should show confirm dialog
    page.on('dialog', dialog => dialog.dismiss());
    await page.click('button:has-text("Close Anyway")');

    // Modal should still be visible after dismissing the confirm
    await expect(page.locator('h3:has-text("API Key Created")')).toBeVisible();
  });

  test('should show key in list after creation', async ({ page }) => {
    // The Copy click below only arms `keyCopied` to suppress the
    // "not copied" confirm on dismiss. Stub rather than grant (Chromium-only).
    await installClipboardSpy(page);
    await page.goto('/portal/api-keys');
    await page.waitForLoadState('networkidle');

    const uniqueDesc = `Test Key ${Date.now()}`;

    // Create a key
    await page.click('button:has-text("Create Key")');
    await page.fill('input[placeholder="e.g., Production API"]', uniqueDesc);
    await page.click('button[type="submit"]:has-text("Create Key")');

    // Wait for success modal and copy
    await expect(page.locator('h3:has-text("API Key Created")')).toBeVisible({ timeout: 10000 });
    await page.click('button:has-text("Copy")');
    await page.click('button:has-text("Done")');

    // Wait for modal to close and list to refresh
    await expect(page.locator('h3:has-text("API Key Created")')).not.toBeVisible();

    // Verify key appears in the table
    await expect(page.locator(`text=${uniqueDesc}`)).toBeVisible();
    await expect(page.locator('text=Active').first()).toBeVisible();
  });

  test('portal layout should be responsive', async ({ page }) => {
    await page.goto('/portal');
    await page.waitForLoadState('networkidle');

    // The app frame at every width: the shell's top bar with the page's
    // title, and the section tabs (they scroll sideways when narrow; no
    // drawer). specs/Design-System/WebUI/portal-and-admin.md PORT-1..PORT-4.
    for (const size of [
      { width: 1200, height: 800 },
      { width: 375, height: 667 },
    ]) {
      await page.setViewportSize(size);
      await expect(page.getByTestId('navbar')).toBeVisible();
      await expect(page.locator('h1:has-text("Dashboard")')).toBeVisible();
      await expect(page.locator('[data-testid="section-tabs"] a[href="/portal"]')).toHaveAttribute(
        'aria-current',
        'page',
      );
    }
  });

  test('portal renders in the app frame, labelled Portal', async ({ page }) => {
    await page.goto('/portal');
    await page.waitForLoadState('networkidle');

    // The same frame as every app page (the operator, 2026-11-24): no
    // portal-specific accent; the area is named by its section header.
    await expect(page.getByTestId('app-frame')).toBeVisible();
    await expect(page.getByRole('navigation', { name: 'Portal sections' })).toBeVisible();
  });
});
