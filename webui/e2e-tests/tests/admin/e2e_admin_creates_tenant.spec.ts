/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * E2E Test: Admin Creates Tenant
 *
 * Tests the complete flow of an admin creating a new tenant:
 * 1. Navigate to admin dashboard
 * 2. Go to tenants page
 * 3. Click "New Tenant" button
 * 4. Fill in tenant details
 * 5. Submit the form
 * 6. Verify tenant appears in the list
 */

import { test, expect, Page } from '@playwright/test';
import { EXISTING_TENANT_SLUG } from '../../test-helpers/admin-api-fixtures';

// These tests drive the real Admin API backend (platform/crates/ah-admin-api), which
// start-servers.sh boots alongside the mock REST API.
test.describe('Admin Creates Tenant', () => {
  // Use serial mode to avoid test interference
  test.describe.configure({ mode: 'serial' });

  // Increase timeout for admin UI tests
  test.setTimeout(60000);

  /**
   * Helper to navigate to admin dashboard.
   */
  async function navigateToAdmin(page: Page) {
    await page.goto('/admin');
    await page.waitForLoadState('domcontentloaded');
  }

  /**
   * Helper to wait for loading indicators to disappear.
   */
  async function _waitForLoading(page: Page) {
    // Wait for any loading spinners to disappear
    await page.waitForFunction(
      () => {
        const spinners = document.querySelectorAll('[class*="animate-spin"]');
        return spinners.length === 0;
      },
      { timeout: 10000 },
    );
  }

  test('should display admin dashboard', async ({ page }) => {
    await navigateToAdmin(page);

    // Verify admin dashboard heading is visible (always rendered)
    await expect(page.locator('h1:has-text("Dashboard")')).toBeVisible();

    // The admin sidebar navigation should be visible.
    //
    // Located by their sidebar hrefs rather than by bare text: once the admin
    // API answers, the dashboard body renders its own "Active Tenants",
    // "Suspended Tenants" and "Recent Tenants" labels, so `text=Tenants`
    // resolves to four elements and fails Playwright's strict mode. The nav
    // hrefs are the layout's contract (ADMIN_CORE_SECTION in
    // webui/app/src/lib/nav-registry.ts).
    await expect(
      page.locator('[data-testid="section-tabs"] a[href="/admin/tenants"]'),
    ).toBeVisible();
    await expect(page.locator('[data-testid="section-tabs"] a[href="/admin/audit"]')).toBeVisible();
    await expect(
      page.locator('[data-testid="section-tabs"] a[href="/admin/settings"]'),
    ).toBeVisible();
  });

  test('should navigate to tenants list', async ({ page }) => {
    await navigateToAdmin(page);

    // Click on Tenants in the sidebar
    await page.click('a[href="/admin/tenants"]');
    await page.waitForURL('/admin/tenants');

    // Verify tenants page is displayed
    await expect(page.locator('h1:has-text("Tenants")')).toBeVisible();
    await expect(page.locator('text=Manage tenant organizations')).toBeVisible();
  });

  test('should navigate to create tenant page', async ({ page }) => {
    await page.goto('/admin/tenants');
    await page.waitForLoadState('domcontentloaded');

    // Click "New Tenant" button
    await page.click('a:has-text("New Tenant")');
    await page.waitForURL('/admin/tenants/new');

    // Verify create tenant form is displayed
    await expect(page.locator('h2:has-text("Create New Tenant")')).toBeVisible();
    await expect(page.locator('input#name')).toBeVisible();
    await expect(page.locator('input#slug')).toBeVisible();
  });

  test('should auto-generate slug from name', async ({ page }) => {
    await page.goto('/admin/tenants/new');
    await page.waitForLoadState('domcontentloaded');

    // Wait for SolidJS hydration by ensuring the input is interactive
    const nameInput = page.locator('input#name');
    await nameInput.click();
    await page.waitForTimeout(500);

    // Type organization name character-by-character to ensure SolidJS event delegation picks it up
    await nameInput.fill('');
    await nameInput.pressSequentially('Acme Corporation', { delay: 20 });

    // Verify slug is auto-generated
    await expect(page.locator('input#slug')).toHaveValue('acme-corporation');

    // Clear and type a name with special characters
    await nameInput.fill('');
    await nameInput.pressSequentially('Test & Company 123', { delay: 20 });
    await expect(page.locator('input#slug')).toHaveValue('test-company-123');
  });

  test('should show validation error for empty name', async ({ page }) => {
    await page.goto('/admin/tenants/new');
    await page.waitForLoadState('domcontentloaded');

    // Clear name and try to submit
    await page.fill('input#name', '');
    await page.fill('input#slug', 'test-slug');
    await page.click('button:has-text("Create Tenant")');

    // HTML5 validation should prevent submission
    // Check that the name input is invalid
    const nameInput = page.locator('input#name');
    await expect(nameInput).toBeFocused();
  });

  test('should show validation error for invalid slug', async ({ page }) => {
    await page.goto('/admin/tenants/new');
    await page.waitForLoadState('domcontentloaded');

    // Use pressSequentially to trigger SolidJS event delegation (onInput)
    // page.fill does not fire input events that SolidJS's delegated handlers pick up
    const nameInput = page.locator('input#name');
    await nameInput.click();
    await page.waitForTimeout(500);
    await nameInput.pressSequentially('Test Company', { delay: 20 });

    // Enter invalid slug (starts with number)
    const slugInput = page.locator('input#slug');
    await slugInput.fill('');
    await slugInput.pressSequentially('123-invalid', { delay: 20 });

    await page.click('button:has-text("Create Tenant")');

    // Should show validation error (full message includes additional guidance)
    await expect(page.locator('text=Slug must start with a letter')).toBeVisible({ timeout: 5000 });
  });

  test('should create tenant successfully', async ({ page }) => {
    await page.goto('/admin/tenants/new');
    await page.waitForLoadState('domcontentloaded');

    const uniqueName = `Test Org ${Date.now()}`;
    const uniqueSlug = `test-org-${Date.now()}`;

    // Fill in tenant details
    await page.fill('input#name', uniqueName);
    await page.fill('input#slug', uniqueSlug);

    // Submit the form
    await page.click('button:has-text("Create Tenant")');

    // Wait for navigation to tenant detail page
    await page.waitForURL(/\/admin\/tenants\/[a-f0-9-]+$/);

    // Verify we're on the tenant detail page
    await expect(page.locator(`h1:has-text("${uniqueName}")`)).toBeVisible();
    await expect(page.locator(`code:has-text("${uniqueSlug}")`)).toBeVisible();
  });

  test('should show error for duplicate slug', async ({ page }) => {
    await page.goto('/admin/tenants/new');
    await page.waitForLoadState('domcontentloaded');

    // Try to create a tenant with an existing slug. The harness seeds a tenant
    // with exactly this slug (see seed-admin-api.mjs), so the backend really
    // does answer 409 here.
    await page.fill('input#name', 'Duplicate Test');
    await page.fill('input#slug', EXISTING_TENANT_SLUG);

    await page.click('button:has-text("Create Tenant")');

    // Should show conflict error
    await expect(page.locator('text=already exists')).toBeVisible({ timeout: 10000 });
  });

  test('should cancel and return to tenants list', async ({ page }) => {
    await page.goto('/admin/tenants/new');
    await page.waitForLoadState('domcontentloaded');

    // Fill some data
    await page.fill('input#name', 'Will Cancel');

    // Click cancel
    await page.click('a:has-text("Cancel")');

    // Should return to tenants list
    await page.waitForURL('/admin/tenants');
    await expect(page.locator('h1:has-text("Tenants")')).toBeVisible();
  });

  test('should search tenants in the list', async ({ page }) => {
    await page.goto('/admin/tenants');
    await page.waitForLoadState('domcontentloaded');

    // Find search input
    const searchInput = page.locator('input[placeholder*="Search"]');
    await expect(searchInput).toBeVisible();

    // Type search query
    await searchInput.fill('test');

    // Wait for results to filter (client-side filtering)
    await page.waitForTimeout(300);

    // Verify search is working by checking input value
    await expect(searchInput).toHaveValue('test');
  });

  test('should filter tenants by status', async ({ page }) => {
    await page.goto('/admin/tenants');
    await page.waitForLoadState('domcontentloaded');

    // Find status filter select
    const statusFilter = page.locator('select[aria-label="Filter by status"]');
    await expect(statusFilter).toBeVisible();

    // Select "Active" filter
    await statusFilter.selectOption('active');

    // Verify filter is applied
    await expect(statusFilter).toHaveValue('active');
  });

  test('admin layout should be responsive', async ({ page }) => {
    await page.goto('/admin');
    await page.waitForLoadState('domcontentloaded');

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
      await expect(page.locator('[data-testid="section-tabs"] a[href="/admin"]')).toHaveAttribute(
        'aria-current',
        'page',
      );
    }
  });
});
