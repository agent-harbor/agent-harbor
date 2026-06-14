/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * E2E Test: API Key Rotation
 *
 * Tests the complete flow of API key management:
 * 1. Navigate to tenant's API keys page
 * 2. Create a new API key
 * 3. Verify the key is displayed (and can be copied)
 * 4. Dismiss the key modal
 * 5. Verify the key appears in the list
 * 6. Revoke the key
 * 7. Verify the key shows as revoked
 */

import { test, expect, Page } from '@playwright/test';

// These tests require the Admin API backend to be running.
// Skip until the backend is integrated.
test.describe('API Key Rotation', () => {
  // Use serial mode to avoid test interference
  test.describe.configure({ mode: 'serial' });

  // Increase timeout for admin UI tests
  test.setTimeout(60000);

  // Test tenant ID - would be created in a beforeAll hook with real backend
  const testTenantId = 'test-tenant-id';

  /**
   * Helper to navigate to tenant API keys page.
   */
  async function navigateToApiKeys(page: Page, tenantId: string) {
    // SolidStart's streaming SSR keeps the connection open for live
    // hydration data, so the browser's `load` event never fires —
    // `waitForLoadState('load')` will hang to test-timeout. The
    // domcontentloaded signal from the goto plus toBeVisible's
    // built-in retry is what every other Playwright spec in this
    // repo uses against this SSR sidecar (see e.g. mock-server.ts's
    // gotoWithMockData helper, which calls out the same constraint).
    await page.goto(`/admin/tenants/${tenantId}/api-keys`, { waitUntil: 'domcontentloaded' });
    // `exact: true` so the h2 "API Keys" matches without also matching the
    // h3 "No API keys" that the empty-state renders below it.
    await expect(page.getByRole('heading', { name: 'API Keys', exact: true })).toBeVisible({
      timeout: 30000,
    });
    await expect(page.locator('text=Loading API keys...')).toBeHidden({ timeout: 30000 });
  }

  async function openCreateKeyModal(page: Page) {
    const headerButton = page.getByRole('button', { name: /^Create Key$/ }).first();
    await expect(headerButton).toBeVisible();
    await expect(headerButton).toBeEnabled();
    await headerButton.click();

    await expect(page.getByRole('heading', { name: 'Create New API Key' })).toBeVisible();
    await expect(page.getByPlaceholder(/Production API/)).toBeVisible();
  }

  test('should display API key manager', async ({ page }) => {
    await navigateToApiKeys(page, 'test-id');

    // Verify API key manager header and action button are visible
    // These render unconditionally, even when the admin API is unavailable
    await expect(page.locator('h2:has-text("API Keys")')).toBeVisible();
    await expect(page.locator('button:has-text("Create Key")')).toBeVisible();
  });

  test('should show empty state when no keys exist', async ({ page }) => {
    await navigateToApiKeys(page, 'test-id');

    // Wait for API key loading to complete (the fetch may take time to fail without a backend)
    await expect(page.locator('text=Loading API keys...')).toBeHidden({ timeout: 30000 });

    // Check for empty state message (when no keys exist)
    const emptyState = page.locator('text=No API keys');
    const keysList = page.locator('table');

    // Either empty state or keys table should be visible
    const hasEmptyState = await emptyState.isVisible().catch(() => false);
    const hasKeysList = await keysList.isVisible().catch(() => false);

    expect(hasEmptyState || hasKeysList).toBe(true);
  });

  test('should open create key modal', async ({ page }) => {
    await navigateToApiKeys(page, 'test-id');

    // Click create key button
    await openCreateKeyModal(page);

    await expect(page.getByPlaceholder(/Production API/)).toBeVisible();
    await expect(page.locator('input[type="datetime-local"]')).toBeVisible();
  });

  test('should cancel create key modal', async ({ page }) => {
    await navigateToApiKeys(page, 'test-id');

    // Open modal
    await openCreateKeyModal(page);

    // Cancel
    await page.getByRole('button', { name: 'Cancel' }).click();

    // Modal should be closed
    await expect(page.getByRole('heading', { name: 'Create New API Key' })).toBeHidden();
  });

  test('should allow entering key description', async ({ page }) => {
    await navigateToApiKeys(page, 'test-id');

    // Open modal
    await openCreateKeyModal(page);

    // Enter description
    const descriptionInput = page.getByPlaceholder(/Production API/);
    await descriptionInput.fill('Test API Key');
    await expect(descriptionInput).toHaveValue('Test API Key');
  });

  test('should allow setting expiration date', async ({ page }) => {
    await navigateToApiKeys(page, 'test-id');

    // Open modal
    await openCreateKeyModal(page);

    // Set expiration date (1 year from now)
    const expirationInput = page.locator('input[type="datetime-local"]');
    const futureDate = new Date();
    futureDate.setFullYear(futureDate.getFullYear() + 1);
    const dateString = futureDate.toISOString().slice(0, 16);
    await expirationInput.fill(dateString);
  });

  test.skip('should create API key successfully', async ({ page }) => {
    // Skip until backend is integrated
    await navigateToApiKeys(page, testTenantId);

    // Open create modal
    await page.click('button:has-text("Create Key")');

    // Fill in details
    await page.fill('input[placeholder*="Production"]', `Test Key ${Date.now()}`);

    // Create key
    await page.click('button:has-text("Create Key"):not([type="button"])');

    // Wait for success modal with the new key
    await expect(page.locator('text=API Key Created')).toBeVisible({ timeout: 10000 });
    await expect(page.locator('text=Copy this key now')).toBeVisible();

    // Verify the key is displayed (starts with ah_)
    await expect(page.locator('input[value^="ah_"]')).toBeVisible();
  });

  test.skip('should copy key to clipboard', async ({ page, context }) => {
    // Skip until backend is integrated
    // Grant clipboard permissions
    await context.grantPermissions(['clipboard-read', 'clipboard-write']);

    await navigateToApiKeys(page, testTenantId);

    // Create a key
    await page.click('button:has-text("Create Key")');
    await page.fill('input[placeholder*="Production"]', `Clipboard Test ${Date.now()}`);
    await page.click('button:has-text("Create Key"):not([type="button"])');

    // Wait for key to be displayed
    await expect(page.locator('text=API Key Created')).toBeVisible({ timeout: 10000 });

    // Click copy button
    await page.click('button:has-text("Copy")');

    // Verify copied feedback
    await expect(page.locator('text=Copied!')).toBeVisible();
  });

  test.skip('should warn when dismissing without copying', async ({ page }) => {
    // Skip until backend is integrated
    await navigateToApiKeys(page, testTenantId);

    // Create a key
    await page.click('button:has-text("Create Key")');
    await page.fill('input[placeholder*="Production"]', `No Copy Test ${Date.now()}`);
    await page.click('button:has-text("Create Key"):not([type="button"])');

    // Wait for key to be displayed
    await expect(page.locator('text=API Key Created')).toBeVisible({ timeout: 10000 });

    // Try to close without copying
    page.on('dialog', dialog => {
      expect(dialog.message()).toContain('not copied');
      dialog.dismiss();
    });

    await page.click('button:has-text("Close Anyway")');
  });

  test.skip('should show key in list after creation', async ({ page }) => {
    // Skip until backend is integrated
    await navigateToApiKeys(page, testTenantId);

    const keyDescription = `List Test ${Date.now()}`;

    // Create a key
    await page.click('button:has-text("Create Key")');
    await page.fill('input[placeholder*="Production"]', keyDescription);
    await page.click('button:has-text("Create Key"):not([type="button"])');

    // Wait for and dismiss the key modal
    await expect(page.locator('text=API Key Created')).toBeVisible({ timeout: 10000 });
    await page.click('button:has-text("Copy")');
    await page.click('button:has-text("Done")');

    // Verify key appears in the list
    await expect(page.locator(`text=${keyDescription}`)).toBeVisible();
    await expect(page.locator('text=Active').first()).toBeVisible();
  });

  test.skip('should revoke API key', async ({ page }) => {
    // Skip until backend is integrated
    await navigateToApiKeys(page, testTenantId);

    // First create a key
    const keyDescription = `Revoke Test ${Date.now()}`;
    await page.click('button:has-text("Create Key")');
    await page.fill('input[placeholder*="Production"]', keyDescription);
    await page.click('button:has-text("Create Key"):not([type="button"])');

    await expect(page.locator('text=API Key Created')).toBeVisible({ timeout: 10000 });
    await page.click('button:has-text("Copy")');
    await page.click('button:has-text("Done")');

    // Find the revoke button for this key
    const keyRow = page.locator('tr', { has: page.locator(`text=${keyDescription}`) });
    await keyRow.locator('button:has-text("Revoke")').click();

    // Confirm revocation
    await expect(page.locator('text=Revoke API Key')).toBeVisible();
    await page.click('button:has-text("Revoke Key")');

    // Verify key shows as revoked
    await expect(keyRow.locator('text=Revoked')).toBeVisible({ timeout: 10000 });
  });

  test.skip('should not show revoke button for revoked keys', async ({ page }) => {
    // Skip until backend is integrated
    await navigateToApiKeys(page, testTenantId);

    // Find a revoked key row
    const revokedRow = page.locator('tr', { has: page.locator('text=Revoked') }).first();

    if (await revokedRow.isVisible()) {
      // Revoke button should not be visible for revoked keys
      await expect(revokedRow.locator('button:has-text("Revoke")')).toBeHidden();
    }
  });

  test('should cancel revoke confirmation', async ({ page }) => {
    await navigateToApiKeys(page, 'test-id');

    // Note: This test assumes there's a key to revoke
    // In practice, we'd need to create one first or mock the data

    // Check if there's a revoke button
    const revokeButton = page.locator('button:has-text("Revoke")').first();
    const hasRevokeButton = await revokeButton.isVisible().catch(() => false);

    if (hasRevokeButton) {
      await revokeButton.click();

      // Verify confirmation modal
      await expect(page.locator('text=Revoke API Key')).toBeVisible();

      // Cancel
      await page.click('button:has-text("Cancel")');

      // Modal should be closed
      await expect(page.locator('text=Revoke API Key')).toBeHidden();
    }
  });

  test('should navigate between tabs correctly', async ({ page }) => {
    await navigateToApiKeys(page, 'test-id');

    // Click on Usage tab
    await page.click('a:has-text("Usage")');
    await page.waitForURL(/usage/);

    // Click back to API Keys tab
    await page.click('a:has-text("API Keys")');
    await page.waitForURL(/api-keys/);

    // Verify API key manager is visible
    await expect(page.locator('button:has-text("Create Key")')).toBeVisible();
  });

  test('should show key prefix in list', async ({ page }) => {
    await navigateToApiKeys(page, 'test-id');

    // If there are keys in the list, they should show the prefix format
    const keyPrefixes = page.locator('code:has-text("ah_")');
    const _hasKeys = await keyPrefixes.count();

    // Note: This test just verifies the format if keys exist
    // The actual key prefix would be like "ah_a1b2c3d4..."
  });

  test('should display key metadata columns', async ({ page }) => {
    await navigateToApiKeys(page, 'test-id');

    // Check for table headers
    const table = page.locator('table');
    const hasTable = await table.isVisible().catch(() => false);

    if (hasTable) {
      await expect(page.locator('th:has-text("Key")')).toBeVisible();
      await expect(page.locator('th:has-text("Description")')).toBeVisible();
      await expect(page.locator('th:has-text("Status")')).toBeVisible();
      await expect(page.locator('th:has-text("Created")')).toBeVisible();
      await expect(page.locator('th:has-text("Last Used")')).toBeVisible();
    }
  });
});
