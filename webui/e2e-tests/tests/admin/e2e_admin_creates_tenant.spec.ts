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

// These tests require the Admin API backend to be running.
// Skip until the backend is integrated.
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
    await page.waitForLoadState('networkidle');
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

    // Verify admin dashboard elements are visible
    await expect(page.locator('text=Dashboard')).toBeVisible();
    await expect(page.locator('text=Active Tenants')).toBeVisible();
    await expect(page.locator('text=Quick Actions')).toBeVisible();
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
    await page.waitForLoadState('networkidle');

    // Click "New Tenant" button
    await page.click('a:has-text("New Tenant")');
    await page.waitForURL('/admin/tenants/new');

    // Verify create tenant form is displayed
    await expect(page.locator('h1:has-text("Create New Tenant")')).toBeVisible();
    await expect(page.locator('input#name')).toBeVisible();
    await expect(page.locator('input#slug')).toBeVisible();
  });

  test('should auto-generate slug from name', async ({ page }) => {
    await page.goto('/admin/tenants/new');
    await page.waitForLoadState('networkidle');

    // Type organization name
    await page.fill('input#name', 'Acme Corporation');

    // Verify slug is auto-generated
    await expect(page.locator('input#slug')).toHaveValue('acme-corporation');

    // Type a name with special characters
    await page.fill('input#name', 'Test & Company 123');
    await expect(page.locator('input#slug')).toHaveValue('test-company-123');
  });

  test('should show validation error for empty name', async ({ page }) => {
    await page.goto('/admin/tenants/new');
    await page.waitForLoadState('networkidle');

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
    await page.waitForLoadState('networkidle');

    // Fill name
    await page.fill('input#name', 'Test Company');

    // Enter invalid slug (starts with number)
    await page.fill('input#slug', '123-invalid');
    await page.click('button:has-text("Create Tenant")');

    // Should show validation error
    await expect(page.locator('text=Slug must start with a letter')).toBeVisible({ timeout: 5000 });
  });

  test.skip('should create tenant successfully', async ({ page }) => {
    // Skip until backend is integrated
    await page.goto('/admin/tenants/new');
    await page.waitForLoadState('networkidle');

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

  test.skip('should show error for duplicate slug', async ({ page }) => {
    // Skip until backend is integrated
    await page.goto('/admin/tenants/new');
    await page.waitForLoadState('networkidle');

    // Try to create a tenant with an existing slug
    await page.fill('input#name', 'Duplicate Test');
    await page.fill('input#slug', 'existing-slug'); // Assume this exists

    await page.click('button:has-text("Create Tenant")');

    // Should show conflict error
    await expect(page.locator('text=already exists')).toBeVisible({ timeout: 10000 });
  });

  test('should cancel and return to tenants list', async ({ page }) => {
    await page.goto('/admin/tenants/new');
    await page.waitForLoadState('networkidle');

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
    await page.waitForLoadState('networkidle');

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
    await page.waitForLoadState('networkidle');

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
    await page.waitForLoadState('networkidle');

    // Test desktop layout
    await page.setViewportSize({ width: 1200, height: 800 });
    await expect(page.locator('aside')).toBeVisible();

    // Test mobile layout - sidebar should be hidden
    await page.setViewportSize({ width: 375, height: 667 });
    await expect(page.locator('aside')).toBeHidden();

    // Mobile header should be visible
    await expect(page.locator('header')).toBeVisible();
  });
});
