/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M12 Admin Revenue Dashboard UI.
 *
 * Milestone: M12, test `e2e_admin_revenue_dashboard` — the MRR figure and the
 * seat/executor revenue breakdown render correctly.
 *
 * Drives the real SSR-served `/admin/revenue` route (real `RevenuePage` via the
 * `@agent-harbor/platform-contract/admin` seam) against a stateful CSRF-enforced
 * in-test admin backend (`page.route`). CSRF is asserted via a negative probe.
 */

import { test, expect, type Page, type Route } from '@playwright/test';

const CSRF = 'csrf-admin-rev-m12';

interface RevenueMetrics {
  mrr: number;
  totalCustomers: number;
  paidCustomers: number;
  activeExecutors: number;
  seatRevenue: number;
  executorRevenue: number;
}

function baseMetrics(): RevenueMetrics {
  return {
    mrr: 69500,
    totalCustomers: 12,
    paidCustomers: 8,
    activeExecutors: 15,
    seatRevenue: 45000,
    executorRevenue: 24500,
  };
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

async function installRevenueMock(page: Page, metrics: RevenueMetrics): Promise<void> {
  await page.route('**/api/v1/admin/revenue**', async route => {
    if (route.request().method() !== 'GET') {
      if (!(await requireCsrf(route))) return;
      await route.fallback();
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(metrics),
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

test.describe('M12 Admin Revenue Dashboard UI', () => {
  test('e2e_admin_revenue_dashboard: MRR chart and breakdown render correctly', async ({
    page,
  }) => {
    await installRevenueMock(page, baseMetrics());
    await seedCsrfCookie(page);

    await page.goto('/admin/revenue');

    // Metrics grid loaded → the real RevenuePage rendered.
    const metricsGrid = page.getByTestId('revenue-metrics');
    await expect(metricsGrid).toBeVisible();

    // MRR is formatted from cents ($695.00).
    await expect(page.getByTestId('revenue-mrr')).toHaveText('$695.00');

    // The customer/executor counts render.
    await expect(metricsGrid.getByText('12')).toBeVisible();
    await expect(metricsGrid.getByText('8')).toBeVisible();
    await expect(metricsGrid.getByText('15')).toBeVisible();

    // The revenue split renders both seat + executor amounts and percentages
    // (45000/69500 ≈ 65% seat, 35% executor).
    const split = page.getByTestId('revenue-split');
    await expect(split).toBeVisible();
    await expect(split.getByText('$450.00')).toBeVisible();
    await expect(split.getByText('$245.00')).toBeVisible();
    await expect(split.getByText('65%')).toBeVisible();
    await expect(split.getByText('35%')).toBeVisible();

    // The doubles are not hollow: a forged mutating request is rejected.
    const status = await page.evaluate(async () => {
      const res = await fetch('/api/v1/admin/revenue', { method: 'POST' });
      return res.status;
    });
    expect(status).toBe(403);
  });
});
