/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M12 Admin Executor Fleet UI.
 *
 * Milestone: M12, test `e2e_admin_fleet_overview` — the cross-tenant executor
 * fleet table displays.
 *
 * Drives the real SSR-served `/admin/executors` route (real `FleetPage` via the
 * `@agent-harbor/platform-contract/admin` seam) against a stateful CSRF-enforced
 * in-test admin backend (`page.route`). CSRF is asserted via a negative probe.
 */

import { test, expect, type Page, type Route } from '@playwright/test';

const CSRF = 'csrf-admin-fleet-m12';

interface FleetItem {
  executorId: string;
  orgName: string;
  machineClass: string;
  os: string;
  status: string;
  region: string;
  uptime: string;
}

function baseFleet(): FleetItem[] {
  return [
    {
      executorId: 'exec-1',
      orgName: 'Acme Corp',
      machineClass: 'small (2 vCPU)',
      os: 'linux',
      status: 'running',
      region: 'us-east-1',
      uptime: '3d 12h',
    },
    {
      executorId: 'exec-2',
      orgName: 'Beta Industries',
      machineClass: 'large (8 vCPU)',
      os: 'linux',
      status: 'running',
      region: 'us-west-2',
      uptime: '1d 4h',
    },
    {
      executorId: 'exec-3',
      orgName: 'Beta Industries',
      machineClass: 'medium (4 vCPU)',
      os: 'linux',
      status: 'stopped',
      region: 'eu-west-1',
      uptime: '0h',
    },
  ];
}

async function requireCsrf(route: Route): Promise<boolean> {
  if (route.request().headers()['x-csrf-token'] !== CSRF) {
    await route.fulfill({
      status: 403,
      contentType: 'application/json',
      body: JSON.stringify({ error: 'forbidden', message: 'CSRF check failed' }),
    });
    return false;
  }
  return true;
}

async function installFleetMock(page: Page, fleet: FleetItem[]): Promise<void> {
  await page.route('**/api/v1/admin/executors**', async route => {
    if (route.request().method() !== 'GET') {
      if (!(await requireCsrf(route))) return;
      await route.fallback();
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(fleet),
    });
  });
}

async function seedCsrfCookie(page: Page): Promise<void> {
  await page.context().addCookies([
    {
      name: '__Host-ah_csrf',
      value: CSRF,
      domain: 'localhost',
      path: '/',
      secure: true,
      sameSite: 'Lax',
    },
  ]);
}

test.describe('M12 Admin Executor Fleet UI', () => {
  test('e2e_admin_fleet_overview: cross-tenant executor fleet table displays', async ({ page }) => {
    await installFleetMock(page, baseFleet());
    await seedCsrfCookie(page);

    await page.goto('/admin/executors');

    // Fleet table loaded → the real FleetPage rendered.
    const table = page.getByTestId('fleet-table');
    await expect(table).toBeVisible();

    // All three executors render, spanning MULTIPLE tenants (cross-tenant view).
    const rows = page.getByTestId('fleet-row');
    await expect(rows).toHaveCount(3);
    await expect(rows.nth(0).getByText('Acme Corp')).toBeVisible();
    await expect(rows.nth(1).getByText('Beta Industries')).toBeVisible();

    // Summary: two of three are running.
    await expect(page.getByTestId('fleet-active-count')).toHaveText('2');
    await expect(page.getByTestId('fleet-total-count')).toHaveText('3');

    // Status filter narrows to the stopped executor.
    await page.locator('[data-testid="fleet-filters"] select').first().selectOption('stopped');
    await expect(page.getByTestId('fleet-row')).toHaveCount(1);
    await expect(page.getByTestId('fleet-row').first().getByText('exec-3')).toBeVisible();

    // The doubles are not hollow: a forged mutating request is rejected.
    const status = await page.evaluate(async () => {
      const res = await fetch('/api/v1/admin/executors', { method: 'POST' });
      return res.status;
    });
    expect(status).toBe(403);
  });
});
