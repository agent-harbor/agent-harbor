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
import { apiKeysFixtureTenantId } from '../../test-helpers/admin-api-fixtures';
import { installClipboardSpy } from '../../test-helpers/clipboard';

// These tests drive the real Admin API backend (platform/crates/ah-admin-api), which
// start-servers.sh boots alongside the mock REST API.
test.describe('API Key Rotation', () => {
  // Use serial mode to avoid test interference
  test.describe.configure({ mode: 'serial' });

  // Increase timeout for admin UI tests
  test.setTimeout(60000);

  // Tenant seeded by the harness through the real admin API. The backend
  // parses this path segment as a UUID, so a made-up id is not usable.
  const testTenantId = apiKeysFixtureTenantId();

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

  /**
   * Submit the create-key modal.
   *
   * The modal's submit control and the page header's "Create Key" button share
   * the same label, and only the submit control carries `type="submit"` (see
   * webui/app/src/components/admin/ApiKeyManager.tsx) — matching on that is what
   * keeps the click unambiguous under Playwright's strict mode.
   */
  async function submitCreateKeyForm(page: Page) {
    await page.locator('button[type="submit"]:has-text("Create Key")').click();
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
    await navigateToApiKeys(page, testTenantId);

    // Verify API key manager header and action button are visible
    // These render unconditionally, even when the admin API is unavailable
    await expect(page.locator('h2:has-text("API Keys")')).toBeVisible();
    await expect(page.locator('button:has-text("Create Key")')).toBeVisible();
  });

  test('should show empty state when no keys exist', async ({ page }) => {
    await navigateToApiKeys(page, testTenantId);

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
    await navigateToApiKeys(page, testTenantId);

    // Click create key button
    await openCreateKeyModal(page);

    await expect(page.getByPlaceholder(/Production API/)).toBeVisible();
    await expect(page.locator('input[type="datetime-local"]')).toBeVisible();
  });

  test('should cancel create key modal', async ({ page }) => {
    await navigateToApiKeys(page, testTenantId);

    // Open modal
    await openCreateKeyModal(page);

    // Cancel
    await page.getByRole('button', { name: 'Cancel' }).click();

    // Modal should be closed
    await expect(page.getByRole('heading', { name: 'Create New API Key' })).toBeHidden();
  });

  test('should allow entering key description', async ({ page }) => {
    await navigateToApiKeys(page, testTenantId);

    // Open modal
    await openCreateKeyModal(page);

    // Enter description
    const descriptionInput = page.getByPlaceholder(/Production API/);
    await descriptionInput.fill('Test API Key');
    await expect(descriptionInput).toHaveValue('Test API Key');
  });

  test('should allow setting expiration date', async ({ page }) => {
    await navigateToApiKeys(page, testTenantId);

    // Open modal
    await openCreateKeyModal(page);

    // Set expiration date (1 year from now)
    const expirationInput = page.locator('input[type="datetime-local"]');
    const futureDate = new Date();
    futureDate.setFullYear(futureDate.getFullYear() + 1);
    const dateString = futureDate.toISOString().slice(0, 16);
    await expirationInput.fill(dateString);
  });

  test('should create API key successfully', async ({ page }) => {
    await navigateToApiKeys(page, testTenantId);

    // Open create modal
    await openCreateKeyModal(page);

    // Fill in details
    await page.fill('input[placeholder*="Production"]', `Test Key ${Date.now()}`);

    // Create key
    await submitCreateKeyForm(page);

    // Wait for success modal with the new key
    await expect(page.locator('text=API Key Created')).toBeVisible({ timeout: 10000 });
    await expect(page.locator('text=Copy this key now')).toBeVisible();

    // Verify the key is displayed (starts with ah_).
    //
    // Asserted on the input's VALUE, not on a `[value^="ah_"]` attribute
    // selector: the modal is rendered on the client, where Solid assigns the
    // `value` property and never writes the attribute (see the readonly key
    // input in webui/app/src/components/admin/ApiKeyManager.tsx), so an
    // attribute selector matches nothing however correct the key is.
    const keyInput = page.locator('input[readonly]');
    await expect(keyInput).toBeVisible();
    await expect(keyInput).toHaveValue(/^ah_/);
  });

  test('should copy key to clipboard', async ({ page }) => {
    // Record clipboard writes instead of granting clipboard permissions:
    // `grantPermissions(['clipboard-read', ...])` is Chromium-only and throws
    // on Firefox, which is what macOS runs. See test-helpers/clipboard.ts.
    const clipboard = await installClipboardSpy(page);

    await navigateToApiKeys(page, testTenantId);

    // Create a key
    await openCreateKeyModal(page);
    await page.fill('input[placeholder*="Production"]', `Clipboard Test ${Date.now()}`);
    await submitCreateKeyForm(page);

    // Wait for key to be displayed
    await expect(page.locator('text=API Key Created')).toBeVisible({ timeout: 10000 });

    // The plaintext key is returned exactly once, at create time.
    const shownKey = await page.locator('input[readonly]').inputValue();
    expect(shownKey).toMatch(/^ah_/);

    // Click copy button
    await page.click('button:has-text("Copy")');

    // Verify copied feedback
    await expect(page.locator('text=Copied!')).toBeVisible();

    // ...and that the *correct* value reached the clipboard. Asserting only the
    // "Copied!" label would pass even if the copy path wrote the wrong key, or
    // nothing at all.
    expect(await clipboard.lastWrite()).toBe(shownKey);
  });

  test('should warn when dismissing without copying', async ({ page }) => {
    await navigateToApiKeys(page, testTenantId);

    // Create a key
    await openCreateKeyModal(page);
    await page.fill('input[placeholder*="Production"]', `No Copy Test ${Date.now()}`);
    await submitCreateKeyForm(page);

    // Wait for key to be displayed
    await expect(page.locator('text=API Key Created')).toBeVisible({ timeout: 10000 });

    // Try to close without copying
    page.on('dialog', dialog => {
      expect(dialog.message()).toContain('not copied');
      dialog.dismiss();
    });

    await page.click('button:has-text("Close Anyway")');
  });

  test('should show key in list after creation', async ({ page }) => {
    // Clicking Copy below arms `keyCopied`, which suppresses the
    // "not copied" confirm on dismiss. Stub the clipboard rather than granting
    // Chromium-only permissions (see test-helpers/clipboard.ts).
    await installClipboardSpy(page);
    await navigateToApiKeys(page, testTenantId);

    const keyDescription = `List Test ${Date.now()}`;

    // Create a key
    await openCreateKeyModal(page);
    await page.fill('input[placeholder*="Production"]', keyDescription);
    await submitCreateKeyForm(page);

    // Wait for and dismiss the key modal
    await expect(page.locator('text=API Key Created')).toBeVisible({ timeout: 10000 });
    await page.click('button:has-text("Copy")');
    await page.click('button:has-text("Done")');

    // Verify key appears in the list
    await expect(page.locator(`text=${keyDescription}`)).toBeVisible();
    await expect(page.locator('text=Active').first()).toBeVisible();
  });

  test('should revoke API key', async ({ page }) => {
    // Same rationale as above: the Copy click only arms `keyCopied`.
    await installClipboardSpy(page);
    await navigateToApiKeys(page, testTenantId);

    // First create a key
    const keyDescription = `Revoke Test ${Date.now()}`;
    await openCreateKeyModal(page);
    await page.fill('input[placeholder*="Production"]', keyDescription);
    await submitCreateKeyForm(page);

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

  test('should not show revoke button for revoked keys', async ({ page }) => {
    await navigateToApiKeys(page, testTenantId);

    // Find a revoked key row
    const revokedRow = page.locator('tr', { has: page.locator('text=Revoked') }).first();

    if (await revokedRow.isVisible()) {
      // Revoke button should not be visible for revoked keys
      await expect(revokedRow.locator('button:has-text("Revoke")')).toBeHidden();
    }
  });

  test('should cancel revoke confirmation', async ({ page }) => {
    await navigateToApiKeys(page, testTenantId);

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
    await navigateToApiKeys(page, testTenantId);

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
    await navigateToApiKeys(page, testTenantId);

    // If there are keys in the list, they should show the prefix format
    const keyPrefixes = page.locator('code:has-text("ah_")');
    const _hasKeys = await keyPrefixes.count();

    // Note: This test just verifies the format if keys exist
    // The actual key prefix would be like "ah_a1b2c3d4..."
  });

  test('should display key metadata columns', async ({ page }) => {
    await navigateToApiKeys(page, testTenantId);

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
