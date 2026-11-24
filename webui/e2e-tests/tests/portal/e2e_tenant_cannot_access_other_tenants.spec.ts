/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * E2E Test: Tenant Cannot Access Other Tenants (Security Test)
 *
 * Tests the tenant isolation security controls:
 * 1. Portal users cannot access admin routes
 * 2. Portal users cannot access other tenants' data
 * 3. API calls are properly scoped to current tenant
 * 4. No cross-tenant data leakage in UI
 *
 * These tests verify the security boundaries between tenants
 * and between portal users and admin users.
 */

import { test, expect, Page } from '@playwright/test';

// Security tests to verify tenant isolation.
// Some tests are skipped until backend is integrated with proper auth.
test.describe('Tenant Cannot Access Other Tenants', () => {
  // Use serial mode for security tests
  test.describe.configure({ mode: 'serial' });

  // Increase timeout for security tests
  test.setTimeout(60000);

  /**
   * Helper to navigate to portal dashboard.
   */
  async function navigateToPortal(page: Page) {
    await page.goto('/portal');
    await page.waitForLoadState('networkidle');
  }

  // =========================================================================
  // UI-Level Access Control Tests
  // =========================================================================

  test('portal section tabs should not show admin-only links', async ({ page }) => {
    await navigateToPortal(page);

    // Verify admin-only links are NOT present in the portal's section tabs
    await expect(page.locator('[data-testid="section-tabs"]')).toBeVisible();
    await expect(page.locator('[data-testid="section-tabs"] a[href="/admin"]')).not.toBeVisible();
    await expect(
      page.locator('[data-testid="section-tabs"] a[href="/admin/tenants"]'),
    ).not.toBeVisible();
    await expect(
      page.locator('[data-testid="section-tabs"] a[href="/admin/audit"]'),
    ).not.toBeVisible();
    await expect(
      page.locator('[data-testid="section-tabs"] a[href="/admin/settings"]'),
    ).not.toBeVisible();
  });

  test('portal should only show tenant-scoped navigation', async ({ page }) => {
    await navigateToPortal(page);

    // Verify portal navigation items are present, scoped to the portal's
    // section tabs (webui/app/src/routes/portal.tsx): the app menu in the top
    // bar links portal pages too.
    await expect(page.locator('[data-testid="section-tabs"] a[href="/portal"]')).toBeVisible();
    await expect(
      page.locator('[data-testid="section-tabs"] a[href="/portal/api-keys"]'),
    ).toBeVisible();
    await expect(
      page.locator('[data-testid="section-tabs"] a[href="/portal/usage"]'),
    ).toBeVisible();
    await expect(page.locator('[data-testid="section-tabs"] a[href="/portal/docs"]')).toBeVisible();
    await expect(
      page.locator('[data-testid="section-tabs"] a[href="/portal/support"]'),
    ).toBeVisible();
    // Billing is NOT asserted here: it is a capability-gated nav item
    // (`requires: 'billing'` on the Billing entry of PORTAL_CORE_SECTION in
    // webui/app/src/lib/nav-registry.ts), so it is absent on a deployment
    // without the commercial billing capability — which is the configuration
    // this suite runs in.
  });

  test('portal dashboard should not expose tenant list', async ({ page }) => {
    await navigateToPortal(page);

    // The portal dashboard should show current tenant info only
    // It should NOT show a list of other tenants
    await expect(page.locator('text=All Tenants')).not.toBeVisible();
    await expect(page.locator('text=Manage tenant organizations')).not.toBeVisible();

    // Should show "Your" or current tenant context
    await expect(page.locator('text=Welcome to your Agent Harbor tenant portal')).toBeVisible();
  });

  test('API keys page should not show tenant selector', async ({ page }) => {
    await page.goto('/portal/api-keys');
    await page.waitForLoadState('networkidle');

    // Should show "Your API Keys" (singular tenant context)
    await expect(page.locator('h2:has-text("Your API Keys")')).toBeVisible();

    // Should NOT show a dropdown to select different tenants
    await expect(page.locator('select[aria-label*="tenant"]')).not.toBeVisible();
    await expect(page.locator('text=Select Tenant')).not.toBeVisible();
  });

  test('usage page should not show cross-tenant comparison', async ({ page }) => {
    await page.goto('/portal/usage');
    await page.waitForLoadState('networkidle');

    // Should show "Your Usage" (singular tenant context)
    await expect(page.locator('h2:has-text("Your Usage")')).toBeVisible();

    // Should NOT show comparison with other tenants
    await expect(page.locator('text=Other Tenants')).not.toBeVisible();
    await expect(page.locator('text=Compare')).not.toBeVisible();
  });

  // =========================================================================
  // Route Access Control Tests
  // =========================================================================

  test.skip('portal user cannot directly access admin routes', async ({ page }) => {
    // Skip until auth is implemented
    // When auth is in place, this test should verify portal users
    // are redirected or shown access denied when trying to access /admin/*

    // Try to navigate to admin dashboard
    await page.goto('/admin');

    // Should be redirected to login or shown access denied
    // (The exact behavior depends on auth implementation)
    await expect(page.url()).not.toContain('/admin');
  });

  test.skip('portal user cannot access admin tenant list', async ({ page }) => {
    // Skip until auth is implemented
    await page.goto('/admin/tenants');

    // Should not be able to see the tenant list
    await expect(page.url()).not.toContain('/admin/tenants');
  });

  test.skip('portal user cannot access admin audit logs', async ({ page }) => {
    // Skip until auth is implemented
    await page.goto('/admin/audit');

    // Should not be able to see audit logs
    await expect(page.url()).not.toContain('/admin/audit');
  });

  // =========================================================================
  // API-Level Security Tests
  // =========================================================================

  test('portal API should not expose other tenant IDs', async ({ page }) => {
    await page.goto('/portal');
    await page.waitForLoadState('networkidle');

    // Intercept API calls and verify no cross-tenant data
    let hasOtherTenantIds = false;

    page.on('response', async response => {
      if (response.url().includes('/portal/')) {
        const body = await response.text();
        // Check if response contains multiple tenant_ids
        // (would indicate data leakage)
        const tenantIdMatches = body.match(/tenant_id/g);
        if (tenantIdMatches && tenantIdMatches.length > 1) {
          // Multiple tenant_id occurrences might indicate a list
          // This is a simplified check - actual check depends on API structure
          hasOtherTenantIds = true;
        }
      }
    });

    // Navigate through portal pages
    await page.click('a[href="/portal/api-keys"]');
    await page.waitForLoadState('networkidle');

    expect(hasOtherTenantIds).toBeFalsy();
  });

  test('API calls should be scoped to current tenant', async ({ page }) => {
    const apiCalls: string[] = [];

    // Monitor API calls
    page.on('request', request => {
      if (request.url().includes('/portal/')) {
        apiCalls.push(request.url());
      }
    });

    await page.goto('/portal/api-keys');
    await page.waitForLoadState('networkidle');

    // Verify API calls don't include other tenant IDs in URLs
    for (const url of apiCalls) {
      // Portal API should not require tenant ID in URL
      // (it should be inferred from auth)
      expect(url).not.toMatch(/\/tenants\/[a-f0-9-]+/);
    }
  });

  // =========================================================================
  // Error Handling Security Tests
  // =========================================================================

  test('should not leak tenant info in error messages', async ({ page }) => {
    // Intercept responses and check error messages
    let leaksInfo = false;

    page.on('response', async response => {
      if (!response.ok()) {
        const body = await response.text();
        // Error messages should not contain other tenant IDs or names
        if (body.includes('tenant_id:') || body.includes('tenant-')) {
          leaksInfo = true;
        }
      }
    });

    // Try various actions that might produce errors
    await page.goto('/portal');
    await page.waitForLoadState('networkidle');

    expect(leaksInfo).toBeFalsy();
  });

  // =========================================================================
  // Visual Security Tests
  // =========================================================================

  test('portal branding should be distinct from admin', async ({ page }) => {
    // Navigate to portal
    await page.goto('/portal');
    await page.waitForLoadState('networkidle');

    // The section header names the area "Portal", not "Admin"
    await expect(page.getByRole('navigation', { name: 'Portal sections' })).toBeVisible();
    await expect(page.getByRole('navigation', { name: 'Admin sections' })).toHaveCount(0);
  });

  test('portal should show tenant-specific context', async ({ page }) => {
    await navigateToPortal(page);

    // Portal should indicate this is the user's own space
    // Not a multi-tenant admin view
    const personalContext = page.locator('text=Welcome to your').or(page.locator('text=Your'));
    await expect(personalContext.first()).toBeVisible();
  });

  // =========================================================================
  // Navigation Security Tests
  // =========================================================================

  test('the way back to Agent Harbor should not go to admin', async ({ page }) => {
    await navigateToPortal(page);

    // The portal is in the app frame: the top bar's app menu leads home.
    await page.getByTestId('nav-hamburger-menu').click();
    const home = page.getByTestId('nav-menu-dashboard');
    await expect(home).toBeVisible();

    // Should go to root, not to admin
    const href = await home.getAttribute('href');
    expect(href).toBe('/');
    expect(href).not.toContain('/admin');
  });

  test('portal pages should not have admin breadcrumbs', async ({ page }) => {
    await page.goto('/portal/api-keys');
    await page.waitForLoadState('networkidle');

    // Should not show admin in any breadcrumbs
    await expect(page.locator('nav[aria-label="Breadcrumb"] >> text=Admin')).not.toBeVisible();
  });
});
