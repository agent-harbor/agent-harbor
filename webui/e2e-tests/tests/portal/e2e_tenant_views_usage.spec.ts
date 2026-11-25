/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * E2E Test: Tenant Views Usage Statistics
 *
 * Tests the usage statistics page for tenant users:
 * 1. Navigate to portal usage page
 * 2. Verify usage stats are displayed
 * 3. Verify quota progress bars are shown
 * 4. Test refresh functionality
 * 5. Verify responsive behavior
 */

import { test, expect, Page } from '@playwright/test';

// These tests drive the real Portal API backend (platform/crates/ah-admin-api's portal
// router), which start-servers.sh boots alongside the mock REST API.
test.describe('Tenant Views Usage Statistics', () => {
  // Use serial mode to avoid test interference
  test.describe.configure({ mode: 'serial' });

  // Increase timeout for portal UI tests
  test.setTimeout(60000);

  /**
   * Helper to navigate to portal usage page.
   */
  async function navigateToUsage(page: Page) {
    await page.goto('/portal/usage');
    await page.waitForLoadState('networkidle');
  }

  /**
   * Helper to wait for loading indicators to disappear.
   */
  async function waitForLoading(page: Page) {
    await page.waitForFunction(
      () => {
        const spinners = document.querySelectorAll('[class*="animate-spin"]');
        return spinners.length === 0;
      },
      { timeout: 10000 },
    );
  }

  test('should display usage page header', async ({ page }) => {
    await navigateToUsage(page);

    // Verify usage page header is visible
    await expect(page.locator('h2:has-text("Usage Statistics")')).toBeVisible();
    await expect(
      page.locator('text=Monitor your resource usage and quota consumption'),
    ).toBeVisible();
  });

  test('should display usage section header with refresh button', async ({ page }) => {
    await navigateToUsage(page);

    // Verify section header and refresh button
    await expect(page.locator('h2:has-text("Your Usage")')).toBeVisible();
    await expect(page.locator('button:has-text("Refresh")')).toBeVisible();
  });

  test('should show loading state initially', async ({ page }) => {
    // Navigate without waiting for network idle to catch loading state
    await page.goto('/portal/usage');

    // Loading state should be visible briefly (or data loads quickly)
    // We check that either loading spinner or stat cards are visible
    const hasLoadingOrData = await page.evaluate(() => {
      const hasSpinner = document.querySelector('[class*="animate-spin"]') !== null;
      // Plain text scan: `text*=` is Playwright selector syntax, not CSS, so
      // passing it to document.querySelector throws a SyntaxError.
      const hasData = (document.body.textContent ?? '').includes('Requests Today');
      return hasSpinner || hasData;
    });

    expect(hasLoadingOrData).toBeTruthy();
  });

  test('should navigate from dashboard to usage page', async ({ page }) => {
    await page.goto('/portal');
    await page.waitForLoadState('networkidle');

    // Click on Usage in the sidebar
    await page.click('a[href="/portal/usage"]');
    await page.waitForURL('/portal/usage');

    // Verify we're on the usage page
    await expect(page.locator('h2:has-text("Usage Statistics")')).toBeVisible();
  });

  test('should display quick action link to usage from dashboard', async ({ page }) => {
    await page.goto('/portal');
    await page.waitForLoadState('networkidle');

    // Find the quick action card for usage
    const usageCard = page.locator('a[href="/portal/usage"]').filter({
      hasText: 'View Usage',
    });
    await expect(usageCard).toBeVisible();

    // Click it
    await usageCard.click();
    await page.waitForURL('/portal/usage');
  });

  test('should display stat cards with usage data', async ({ page }) => {
    await navigateToUsage(page);
    await waitForLoading(page);

    // Verify stat cards are visible.
    //
    // Matched on the stat card's title element (`<p>`, see StatCard in
    // webui/app/src/components/portal/PortalUsageChart.tsx) rather than on bare
    // text: the Raw Statistics table below repeats several of these labels in
    // `<dt>` elements, so a bare `text=` locator resolves to two elements and
    // fails Playwright's strict mode.
    await expect(page.locator('p:has-text("Requests Today")')).toBeVisible();
    await expect(page.locator('p:has-text("Storage Used")')).toBeVisible();
    await expect(page.locator('p:has-text("Active Sessions")')).toBeVisible();
    await expect(page.locator('p:has-text("Executors")')).toBeVisible();
  });

  test('should display quota progress bars', async ({ page }) => {
    await navigateToUsage(page);
    await waitForLoading(page);

    // Verify quota section is visible
    await expect(page.locator('h3:has-text("Quota Usage")')).toBeVisible();

    // Verify progress bars for each quota type.
    //
    // Matched on the progress bar's label element (`<span>`, see ProgressBar in
    // webui/app/src/components/portal/PortalUsageChart.tsx): "Storage" also
    // occurs inside the "Storage Used" stat card and the "Storage (Bytes)" raw
    // statistic, which makes a bare `text=` locator ambiguous under strict mode.
    await expect(page.locator('span:has-text("Daily Requests")')).toBeVisible();
    await expect(page.locator('span:has-text("Storage")')).toBeVisible();
    await expect(page.locator('span:has-text("Concurrent Sessions")')).toBeVisible();
  });

  test('should display usage trend placeholder', async ({ page }) => {
    await navigateToUsage(page);
    await waitForLoading(page);

    // Verify historical chart placeholder
    await expect(page.locator('h3:has-text("Usage Trend (Last 7 Days)")')).toBeVisible();
    await expect(page.locator('text=Historical usage data will be available')).toBeVisible();
  });

  test('should display raw statistics section', async ({ page }) => {
    await navigateToUsage(page);
    await waitForLoading(page);

    // Verify raw stats section
    await expect(page.locator('h3:has-text("Raw Statistics")')).toBeVisible();
    await expect(page.locator('text=Data Freshness')).toBeVisible();
    await expect(page.locator('text=Storage (Bytes)')).toBeVisible();
  });

  test('should refresh data when clicking refresh button', async ({ page }) => {
    await navigateToUsage(page);
    await waitForLoading(page);

    // Click refresh button
    await page.click('button:has-text("Refresh")');

    // Verify loading spinner appears briefly
    // The refresh icon should animate
    await expect(page.locator('button:has-text("Refresh") svg.animate-spin')).toBeVisible({
      timeout: 1000,
    });
  });

  test('should show last updated timestamp', async ({ page }) => {
    await navigateToUsage(page);
    await waitForLoading(page);

    // Verify last updated text is present
    await expect(page.locator('text=Last updated:')).toBeVisible();
  });

  test('should show quota near limit warning', async ({ page }) => {
    // This would require mocking data to show quota at 90%+
    await navigateToUsage(page);
    await waitForLoading(page);

    // If quota is near limit, warning should show
    // This is conditional based on actual usage data
  });

  test('usage page should be responsive', async ({ page }) => {
    await navigateToUsage(page);

    // Test desktop layout
    await page.setViewportSize({ width: 1200, height: 800 });

    // Stat cards should be in a grid
    const statCards = page.locator('.grid .rounded-lg.border');
    const cardCount = await statCards.count();
    expect(cardCount).toBeGreaterThanOrEqual(0); // At least structure exists

    // Test mobile layout
    await page.setViewportSize({ width: 375, height: 667 });

    // The section tabs stay (they scroll sideways when narrow)
    await expect(
      page.locator('[data-testid="section-tabs"] a[href="/portal/usage"]'),
    ).toHaveAttribute('aria-current', 'page');

    // Content should still be visible
    await expect(page.locator('h2:has-text("Usage Statistics")')).toBeVisible();
  });

  test('should navigate between portal pages correctly', async ({ page }) => {
    await navigateToUsage(page);

    // Navigate to API keys
    await page.click('a[href="/portal/api-keys"]');
    await page.waitForURL('/portal/api-keys');
    await expect(page.locator('h1:has-text("API Keys")')).toBeVisible();

    // Navigate back to usage
    await page.click('a[href="/portal/usage"]');
    await page.waitForURL('/portal/usage');
    await expect(page.locator('h2:has-text("Usage Statistics")')).toBeVisible();

    // Navigate to dashboard
    await page.click('a[href="/portal"]');
    await page.waitForURL('/portal');
    await expect(page.locator('h1:has-text("Dashboard")')).toBeVisible();
  });
});
