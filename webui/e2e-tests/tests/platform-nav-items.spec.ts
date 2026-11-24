/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M3 platform shell nav injection.
 *
 * Milestone: M3, test_names `e2e_platform_nav_items_visible` /
 *   `e2e_local_mode_no_platform_nav`
 *   (platform/specs/Platform-Commercial.milestones.org).
 *
 *   - "Portal sidebar shows Members/Invoices when platform mode is active."
 *   - "Portal sidebar hides platform items in local mode."
 *
 * =============================================================================
 * What this drives
 * =============================================================================
 * The portal layout (`webui/app/src/routes/portal.tsx`) renders its sidebar from
 * the capability-gated nav-registry (`webui/app/src/lib/nav-registry.ts`,
 * delivered in M0c). These specs prove the M3 platform-shell integration: when
 * platform capabilities are active the Members / Subscription / Invoices items are
 * injected into the portal sidebar, and in local/non-platform mode those same
 * items are hidden while the core nav (Dashboard, Usage, …) still renders.
 *
 * The capabilities + `/user/me` endpoints are served by in-test doubles
 * (`page.route`), the same harness M2's auth specs use. The portal's nav is
 * its section tab row in the app frame (it was a left sidebar until the
 * operator's decision of 2026-11-24, specs/Design-System/WebUI/portal-and-admin.md).
 */

import { test, expect, type Page } from '@playwright/test';

/** Serve `/api/v1/platform/capabilities` with the given payload. */
async function routeCapabilities(page: Page, caps: Record<string, unknown>): Promise<void> {
  await page.route('**/api/v1/platform/capabilities', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(caps),
    });
  });
}

/** The portal's section tabs (its nav) — scope nav assertions to them. */
function sidebar(page: Page) {
  return page.locator('[data-testid="section-tabs"]');
}

test.describe('e2e_platform_nav_items_visible', () => {
  test('portal sidebar shows Members / Subscription / Invoices when platform mode is active', async ({
    page,
  }) => {
    // Hosted platform mode with teams + billing capabilities, authenticated.
    await routeCapabilities(page, {
      mode: 'hosted',
      auth: true,
      billing: true,
      teams: true,
      managedExecutors: true,
      pdfExport: true,
    });
    await page.route('**/api/v1/user/me', async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ id: 'u-1', email: 'member@agent-harbor.test', name: 'Member' }),
      });
    });

    await page.goto('/portal');

    const nav = sidebar(page);
    // The platform-injected sections + items are visible.
    await expect(nav.getByRole('link', { name: 'Members', exact: true })).toBeVisible();
    await expect(nav.getByRole('link', { name: 'Subscription' })).toBeVisible();
    await expect(nav.getByRole('link', { name: 'Invoices' })).toBeVisible();
    // Section dividers from the platform sections are present.
    await expect(nav.getByText('Organization')).toBeVisible();
    // The core nav is still there.
    await expect(nav.getByRole('link', { name: 'Dashboard' })).toBeVisible();
  });
});

test.describe('e2e_local_mode_no_platform_nav', () => {
  test('portal sidebar hides platform items in local mode', async ({ page }) => {
    // Local/OSS mode — every platform capability is off.
    await routeCapabilities(page, {
      mode: 'local',
      auth: false,
      billing: false,
      teams: false,
      managedExecutors: false,
      pdfExport: false,
    });
    // No hosted auth in local mode, but stub /user/me defensively.
    await page.route('**/api/v1/user/me', async route => {
      await route.fulfill({ status: 401, contentType: 'application/json', body: '{}' });
    });

    await page.goto('/portal');

    const nav = sidebar(page);
    // The core nav renders (local mode does NOT gate the portal itself).
    await expect(nav.getByRole('link', { name: 'Dashboard' })).toBeVisible();
    await expect(nav.getByRole('link', { name: 'Usage' })).toBeVisible();

    // The platform-only items are hidden.
    await expect(nav.getByRole('link', { name: 'Members', exact: true })).toHaveCount(0);
    await expect(nav.getByRole('link', { name: 'Subscription' })).toHaveCount(0);
    await expect(nav.getByRole('link', { name: 'Invoices' })).toHaveCount(0);
    // The platform section dividers are absent.
    await expect(nav.getByText('Organization')).toHaveCount(0);
  });
});
