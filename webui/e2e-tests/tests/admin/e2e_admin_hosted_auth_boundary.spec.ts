/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { test, expect, Page } from '@playwright/test';

const hostedCapabilities = {
  mode: 'hosted',
  auth: true,
  billing: true,
  teams: true,
  managedExecutors: true,
  pdfExport: true,
};

async function mockHostedPortalUser(page: Page) {
  await page.route('**/api/v1/platform/capabilities', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(hostedCapabilities),
    });
  });

  await page.route('**/api/v1/user/me', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        id: 'portal-user',
        email: 'portal@example.com',
        role: 'member',
        roles: ['viewer'],
      }),
    });
  });
}

async function expectAdminAccessDenied(page: Page) {
  await expect(page.getByTestId('hosted-auth-denied')).toBeVisible();
  await expect(page.getByText('Administrator access required')).toBeVisible();
  await expect(page.locator('#admin-main')).toHaveCount(0);
  await expect(page.locator('[data-testid="section-tabs"] a[href="/admin"]')).toHaveCount(0);
  await expect(page.locator('[data-testid="section-tabs"] a[href="/admin/tenants"]')).toHaveCount(
    0,
  );
}

test.describe('Hosted admin auth boundary', () => {
  test('hosted portal user cannot render direct /admin navigation', async ({ page }) => {
    await mockHostedPortalUser(page);

    await page.goto('/admin');

    await expectAdminAccessDenied(page);
    await expect(page.locator('h1:has-text("Dashboard")')).not.toBeVisible();
  });

  test('hosted portal user cannot render direct /admin/tenants navigation', async ({ page }) => {
    await mockHostedPortalUser(page);

    await page.goto('/admin/tenants');

    await expectAdminAccessDenied(page);
    await expect(page.locator('h1:has-text("Tenants")')).not.toBeVisible();
    await expect(page.getByText('Manage tenant organizations')).not.toBeVisible();
  });
});
