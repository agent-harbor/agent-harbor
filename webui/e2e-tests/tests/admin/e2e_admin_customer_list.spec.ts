/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M12 Admin Customer Management UI.
 *
 * Milestone: M12 (platform/specs/Platform-Commercial.milestones.org), test
 * `e2e_admin_customer_list` — the customer table renders with search + plan
 * filter.
 *
 * Drives the real SSR-served `/admin/customers` route, which renders the real
 * `CustomersPage` through the `@agent-harbor/platform-contract/admin` seam,
 * against a stateful CSRF-enforced in-test admin backend installed with
 * Playwright request interception (`page.route`) — the established double
 * harness. The admin list endpoint is a safe GET; the CSRF guard is asserted via
 * a negative probe (a forged mutating request without the header is rejected) so
 * the doubles are proven not hollow.
 */

import { test, expect, type Page, type Route } from '@playwright/test';

const CSRF = 'csrf-admin-m12';

interface AdminCustomer {
  orgId: string;
  orgName: string;
  slug: string;
  plan: string;
  seatsUsed: number;
  mrr: number;
  executorSpend: number;
  status: string;
  createdAt: string;
}

function baseCustomers(): AdminCustomer[] {
  return [
    {
      orgId: 'org-1',
      orgName: 'Acme Corp',
      slug: 'acme-corp',
      plan: 'team',
      seatsUsed: 5,
      mrr: 7500,
      executorSpend: 2000,
      status: 'active',
      createdAt: '2025-01-15T10:00:00Z',
    },
    {
      orgId: 'org-2',
      orgName: 'Beta Industries',
      slug: 'beta-industries',
      plan: 'enterprise',
      seatsUsed: 20,
      mrr: 50000,
      executorSpend: 15000,
      status: 'active',
      createdAt: '2025-03-10T09:00:00Z',
    },
    {
      orgId: 'org-3',
      orgName: 'Gamma Labs',
      slug: 'gamma-labs',
      plan: 'free',
      seatsUsed: 2,
      mrr: 0,
      executorSpend: 0,
      status: 'suspended',
      createdAt: '2025-02-20T14:00:00Z',
    },
  ];
}

/** Reject a mutating call lacking the CSRF mirror header. */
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

/** Install the stateful admin customer-list double (server-side filtering). */
async function installAdminMock(page: Page, customers: AdminCustomer[]): Promise<void> {
  await page.route('**/api/v1/admin/customers**', async route => {
    if (route.request().method() !== 'GET') {
      if (!(await requireCsrf(route))) return;
      await route.fallback();
      return;
    }
    const url = new URL(route.request().url());
    const plan = url.searchParams.get('plan');
    const search = url.searchParams.get('search');
    let list = customers;
    if (plan) list = list.filter(c => c.plan === plan);
    if (search) list = list.filter(c => c.orgName.toLowerCase().includes(search.toLowerCase()));
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(list),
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

test.describe('M12 Admin Customer Management UI', () => {
  test('e2e_admin_customer_list: customer table renders with search and filter', async ({
    page,
  }) => {
    await installAdminMock(page, baseCustomers());
    await seedCsrfCookie(page);

    await page.goto('/admin/customers');

    // The table loaded → the real CustomersPage rendered.
    const table = page.getByTestId('customer-table');
    await expect(table).toBeVisible();

    // All three customers render (sorted by name asc by default).
    const rows = page.getByTestId('customer-row');
    await expect(rows).toHaveCount(3);
    await expect(rows.nth(0).getByTestId('customer-name-link')).toHaveText('Acme Corp');
    await expect(rows.nth(2).getByTestId('customer-name-link')).toHaveText('Gamma Labs');

    // MRR is formatted from cents.
    await expect(rows.nth(1).getByText('$500.00/mo')).toBeVisible();

    // Search narrows to one row (client-side filter via the viewmodel).
    await page.locator('[data-testid="customer-filters"] input').fill('Beta');
    await expect(page.getByTestId('customer-row')).toHaveCount(1);
    await expect(
      page.getByTestId('customer-row').first().getByTestId('customer-name-link'),
    ).toHaveText('Beta Industries');

    // Clear search, then filter by plan → one enterprise customer.
    await page.locator('[data-testid="customer-filters"] input').fill('');
    await page.locator('[data-testid="customer-filters"] select').selectOption('enterprise');
    await expect(page.getByTestId('customer-row')).toHaveCount(1);
    await expect(
      page.getByTestId('customer-row').first().getByTestId('customer-name-link'),
    ).toHaveText('Beta Industries');

    // The doubles are not hollow: a forged mutating request WITHOUT the CSRF
    // header is rejected.
    const status = await page.evaluate(async () => {
      const res = await fetch('/api/v1/admin/customers', { method: 'POST' });
      return res.status;
    });
    expect(status).toBe(403);
  });
});
