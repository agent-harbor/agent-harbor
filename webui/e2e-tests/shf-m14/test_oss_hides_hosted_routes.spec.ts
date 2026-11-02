/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Self-Hosted-Fleet M14 — `test_oss_hides_hosted_routes`.
 *
 * Navigating to a hosted-only route of the WebUI an open-source server serves
 * (here the workstation's `ah daemon serve`, the WebUI of `ah webui`) shows a
 * page saying the area is not available on this server — never a crashed
 * page: no uncaught page error, no error-boundary screen, and the page offers
 * the way back. The dashboard itself still renders afterwards.
 */

import { expect, test } from '@playwright/test';

import { TestLog, removeRoot, startWorkstation, tempRoot } from './fleet-harness';

/**
 * Hosted-only routes and what an open-source server shows for each: the
 * route-level guard (`HostedOnlyRoute`, the admin plane and the tenant
 * portal's hosted pages) or a feature gate's not-available card
 * (`PlatformOnly`).
 */
const HOSTED_ONLY_ROUTES: Array<{ path: string; shows: 'route-guard' | 'feature-gate' }> = [
  // The operator's admin plane (`routes/admin.tsx`).
  { path: '/admin', shows: 'route-guard' },
  { path: '/admin/tenants', shows: 'route-guard' },
  { path: '/admin/tenants/new', shows: 'route-guard' },
  { path: '/admin/customers', shows: 'route-guard' },
  { path: '/admin/executors', shows: 'route-guard' },
  { path: '/admin/revenue', shows: 'route-guard' },
  { path: '/admin/audit', shows: 'route-guard' },
  { path: '/admin/settings', shows: 'route-guard' },
  // The tenant portal's hosted pages (their endpoints are the platform's).
  { path: '/portal', shows: 'route-guard' },
  { path: '/portal/api-keys', shows: 'route-guard' },
  { path: '/portal/usage', shows: 'route-guard' },
  { path: '/portal/support', shows: 'route-guard' },
  // Hosted features gated within a page.
  { path: '/portal/billing', shows: 'feature-gate' },
  { path: '/portal/subscription', shows: 'feature-gate' },
  { path: '/portal/team', shows: 'feature-gate' },
  { path: '/portal/team-management', shows: 'feature-gate' },
  { path: '/portal/executors', shows: 'feature-gate' },
  { path: '/portal/settings', shows: 'feature-gate' },
  { path: '/portal/org-config', shows: 'feature-gate' },
  { path: '/onboarding', shows: 'feature-gate' },
  { path: '/auth/signup', shows: 'feature-gate' },
];

test('test_oss_hides_hosted_routes', async ({ page }) => {
  const log = new TestLog('test_oss_hides_hosted_routes');
  const root = tempRoot('m14-routes');
  const pageErrors: string[] = [];
  page.on('pageerror', error => {
    pageErrors.push(`${page.url()}: ${String(error)}`);
    log.record(`pageerror at ${page.url()}: ${String(error)}`);
  });
  let workstation: Awaited<ReturnType<typeof startWorkstation>> | undefined;
  try {
    workstation = await startWorkstation(root, undefined, log);
    // The local WebUI, signed in, as `ah webui --open` opens it.
    await page.goto(await workstation.loginUrl());

    for (const route of HOSTED_ONLY_ROUTES) {
      await page.goto(`${workstation.restUrl}${route.path}`, { waitUntil: 'domcontentloaded' });
      await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
        timeout: 120_000,
      });
      const unavailable =
        route.shows === 'route-guard'
          ? page.locator('[data-testid="hosted-route-unavailable"]')
          : page.locator('[data-testid="platform-feature-unavailable"]');
      await expect(unavailable, `${route.path} shows the not-available page`).toBeVisible();
      await expect(
        page.locator('[data-testid^="app-error-"]'),
        `${route.path} did not crash`,
      ).toHaveCount(0);
      log.record(`${route.path}: not available, as expected`);
    }

    // The way back works and the dashboard renders.
    await page.goto(`${workstation.restUrl}/admin`, { waitUntil: 'domcontentloaded' });
    await page.locator('[data-testid="hosted-route-unavailable"] a').click();
    await expect(page.locator('[data-testid="task-feed"]')).toBeVisible({ timeout: 120_000 });

    expect(pageErrors, `no page error on any route; ${log.context()}`).toEqual([]);
    log.record('passed');
  } catch (error) {
    log.record(`FAILED: ${String(error)}`);
    throw new Error(`${String(error)}; ${log.context()}`);
  } finally {
    await workstation?.proc.stop();
    removeRoot(root);
  }
});
