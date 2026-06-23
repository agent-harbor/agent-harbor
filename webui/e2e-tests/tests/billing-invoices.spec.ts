/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M8 Billing & Invoices UI.
 *
 * Milestone: M8 (platform/specs/Platform-Commercial.milestones.org). Covers the
 * three required tests:
 *   - e2e_view_invoice_history    — invoice table renders with correct data
 *   - e2e_download_invoice_pdf    — the per-row PDF download link resolves
 *   - e2e_current_period_summary  — cost summary matches seat count + executor hours
 *
 * =============================================================================
 * What this drives
 * =============================================================================
 * A headless browser opens the real SSR-served `/portal/billing` route and drives
 * the real `BillingPage` (rendered through the
 * `@agent-harbor/platform-contract/billing` seam) against a stateful in-test
 * backend installed with Playwright request interception (`page.route`),
 * mirroring the M5/M7 specs. The web dashboard reaches the standalone ah-billing
 * service (M6) THROUGH the access-point proxy; the doubles below stand in for that
 * proxied surface:
 *
 *   - GET    /api/v1/orgs/:org/billing/summary       → current-period summary
 *   - GET    /api/v1/orgs/:org/invoices              → invoice history
 *   - GET    /api/v1/orgs/:org/payment-methods       → saved cards
 *   - GET    /api/v1/orgs/:org/invoices/:id/pdf      → invoice PDF (application/pdf)
 *
 * The doubles are genuinely stateful and CSRF-checked: every MUTATING call is
 * rejected with `403` unless it carries the `X-CSRF-Token` echoed from the
 * readable mirror cookie — exactly the production cookie-session contract. The
 * billing surface is read-only in these flows, so the CSRF guard is asserted via
 * a negative probe (a forged mutating request without the header is rejected) to
 * prove the doubles are not hollow.
 */

import { test, expect, type Page, type Route } from '@playwright/test';

const ORG_ID = 'org-bill-m8';
const CSRF = 'csrf-bill-m8';
const STRIPE_PK = 'pk_test_m8';

interface Invoice {
  id: string;
  number: string | null;
  amountDue: number;
  amountPaid: number;
  currency: string;
  status: 'draft' | 'open' | 'paid' | 'void' | 'uncollectible';
  periodStart: string;
  periodEnd: string;
  pdfUrl: string | null;
  createdAt: string;
}
interface Summary {
  seatCharges: { count: number; ratePerSeat: number; total: number };
  executorCharges: Array<{
    machineClass: string;
    hours: number;
    ratePerHour: number;
    total: number;
  }>;
  totalEstimate: number;
  periodStart: string;
  periodEnd: string;
}
interface Card {
  id: string;
  cardBrand: string;
  cardLast4: string;
  cardExpMonth: number;
  cardExpYear: number;
  isDefault: boolean;
}

interface BillingState {
  summary: Summary;
  invoices: Invoice[];
  cards: Card[];
  /** Records every mutation / pdf fetch the doubles accepted. */
  events: string[];
}

/**
 * Enable the platform capabilities (so the route shell renders the real page,
 * not the local-mode UpgradeCTA) and answer `/user/me` with the authenticated
 * admin + the resolved org context. The capabilities payload carries the Stripe
 * publishable key the shell uses to build its Stripe loader.
 */
async function enablePlatform(page: Page): Promise<void> {
  await page.route('**/api/v1/platform/capabilities', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        mode: 'hosted',
        auth: true,
        billing: true,
        teams: true,
        managedExecutors: true,
        pdfExport: true,
        stripePublishableKey: STRIPE_PK,
      }),
    });
  });
  await page.route('**/api/v1/user/me', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        id: 'u-admin',
        email: 'admin@bill.test',
        name: 'Admin',
        orgId: ORG_ID,
        orgRole: 'admin',
      }),
    });
  });
}

/** Reject a mutating call that does not carry the CSRF mirror header. */
async function requireCsrf(route: Route): Promise<boolean> {
  const csrf = route.request().headers()['x-csrf-token'];
  if (csrf !== CSRF) {
    await route.fulfill({
      status: 403,
      contentType: 'application/json',
      body: JSON.stringify({ error: 'forbidden', message: 'CSRF check failed' }),
    });
    return false;
  }
  return true;
}

/** Install the stateful billing doubles (proxied ah-billing). */
async function installBillingMock(page: Page, state: BillingState): Promise<void> {
  // GET current-period summary.
  await page.route(`**/api/v1/orgs/${ORG_ID}/billing/summary`, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(state.summary),
    });
  });

  // GET a single invoice PDF (application/pdf). Recorded so the test can assert
  // the link genuinely resolved to a PDF document.
  await page.route(`**/api/v1/orgs/${ORG_ID}/invoices/*/pdf`, async route => {
    const url = route.request().url();
    const id = url.split('/invoices/')[1]?.split('/pdf')[0] ?? '';
    state.events.push(`pdf:${id}`);
    // Minimal valid PDF header so the browser treats it as a document.
    await route.fulfill({
      status: 200,
      contentType: 'application/pdf',
      body: `%PDF-1.4\n% invoice ${id}\n%%EOF`,
    });
  });

  // GET invoice history (with optional date filter — applied server-side here so
  // the double is faithful to the rest-client's query contract). Registered after
  // the `/pdf` route; Playwright runs the most-recently-registered handler first,
  // so this glob would otherwise shadow the PDF endpoint — defer those here.
  await page.route(`**/api/v1/orgs/${ORG_ID}/invoices**`, async route => {
    const path = new URL(route.request().url()).pathname;
    if (path.endsWith('/pdf')) {
      await route.fallback();
      return;
    }
    if (route.request().method() !== 'GET') {
      await route.fallback();
      return;
    }
    const url = new URL(route.request().url());
    const start = url.searchParams.get('startDate');
    const end = url.searchParams.get('endDate');
    let invoices = state.invoices;
    if (start) {
      const lo = new Date(start).getTime();
      invoices = invoices.filter(i => new Date(i.createdAt).getTime() >= lo);
    }
    if (end) {
      const hi = new Date(end).getTime() + (24 * 60 * 60 * 1000 - 1);
      invoices = invoices.filter(i => new Date(i.createdAt).getTime() <= hi);
    }
    state.events.push('list-invoices');
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(invoices),
    });
  });

  // GET payment methods / POST add (SetupIntent) / mutations are CSRF-guarded.
  await page.route(`**/api/v1/orgs/${ORG_ID}/payment-methods`, async route => {
    const method = route.request().method();
    if (method === 'GET') {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(state.cards),
      });
      return;
    }
    if (method === 'POST') {
      if (!(await requireCsrf(route))) return;
      state.events.push('setup-intent');
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ clientSecret: 'seti_test_m8_secret' }),
      });
      return;
    }
    await route.fallback();
  });

  // PUT set-default / DELETE remove (CSRF-guarded).
  await page.route(`**/api/v1/orgs/${ORG_ID}/payment-methods/*/default`, async route => {
    if (route.request().method() !== 'PUT') {
      await route.fallback();
      return;
    }
    if (!(await requireCsrf(route))) return;
    state.events.push('set-default');
    await route.fulfill({ status: 204, body: '' });
  });
  await page.route(`**/api/v1/orgs/${ORG_ID}/payment-methods/*`, async route => {
    if (route.request().method() !== 'DELETE') {
      await route.fallback();
      return;
    }
    if (!(await requireCsrf(route))) return;
    state.events.push('remove-card');
    await route.fulfill({ status: 204, body: '' });
  });
}

/** Seed the post-sign-in CSRF mirror cookie the rest-client reads + echoes. */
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

function baseSummary(): Summary {
  return {
    seatCharges: { count: 5, ratePerSeat: 1500, total: 7500 },
    executorCharges: [
      { machineClass: 'small (2 vCPU)', hours: 24.5, ratePerHour: 50, total: 1225 },
      { machineClass: 'large (8 vCPU)', hours: 8, ratePerHour: 200, total: 1600 },
    ],
    totalEstimate: 10325,
    periodStart: '2026-04-01T00:00:00Z',
    periodEnd: '2026-04-30T00:00:00Z',
  };
}

function baseInvoices(): Invoice[] {
  return [
    {
      id: 'inv-1',
      number: 'INV-0001',
      amountDue: 7500,
      amountPaid: 7500,
      currency: 'usd',
      status: 'paid',
      periodStart: '2026-01-01T00:00:00Z',
      periodEnd: '2026-01-31T00:00:00Z',
      pdfUrl: null, // forces the same-origin PDF endpoint fallback
      createdAt: '2026-02-01T00:00:00Z',
    },
    {
      id: 'inv-2',
      number: 'INV-0002',
      amountDue: 8500,
      amountPaid: 8500,
      currency: 'usd',
      status: 'paid',
      periodStart: '2026-02-01T00:00:00Z',
      periodEnd: '2026-02-28T00:00:00Z',
      pdfUrl: null,
      createdAt: '2026-03-01T00:00:00Z',
    },
    {
      id: 'inv-3',
      number: 'INV-0003',
      amountDue: 9800,
      amountPaid: 0,
      currency: 'usd',
      status: 'open',
      periodStart: '2026-03-01T00:00:00Z',
      periodEnd: '2026-03-31T00:00:00Z',
      pdfUrl: null,
      createdAt: '2026-04-01T00:00:00Z',
    },
  ];
}

function makeState(): BillingState {
  return {
    summary: baseSummary(),
    invoices: baseInvoices(),
    cards: [
      {
        id: 'pm-1',
        cardBrand: 'visa',
        cardLast4: '4242',
        cardExpMonth: 12,
        cardExpYear: 2027,
        isDefault: true,
      },
    ],
    events: [],
  };
}

test.describe('M8 Billing & Invoices UI', () => {
  test('e2e_view_invoice_history: invoice table renders with correct data', async ({ page }) => {
    const state = makeState();
    await enablePlatform(page);
    await installBillingMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/billing');

    // The invoice history section loaded → the page is the real BillingPage,
    // not the UpgradeCTA.
    const section = page.getByTestId('invoice-history-section');
    await expect(section).toBeVisible();

    // All three invoices render, newest-first (INV-0003 created Apr 1 is first).
    const rows = page.getByTestId('invoice-row');
    await expect(rows).toHaveCount(3);
    await expect(rows.nth(0).getByTestId('invoice-number')).toHaveText('INV-0003');
    await expect(rows.nth(2).getByTestId('invoice-number')).toHaveText('INV-0001');

    // Amounts and statuses are projected correctly.
    await expect(rows.nth(0).getByTestId('invoice-amount')).toHaveText('$98.00');
    await expect(rows.nth(0).getByTestId('invoice-status')).toHaveText('Open');
    await expect(rows.nth(2).getByTestId('invoice-amount')).toHaveText('$75.00');
    await expect(rows.nth(2).getByTestId('invoice-status')).toHaveText('Paid');

    // The date filter narrows the list (only March-created INV-0002 remains).
    await page.getByTestId('invoice-filter-start').fill('2026-03-01');
    await page.getByTestId('invoice-filter-end').fill('2026-03-31');
    await expect(page.getByTestId('invoice-row')).toHaveCount(1);
    await expect(page.getByTestId('invoice-row').first().getByTestId('invoice-number')).toHaveText(
      'INV-0002',
    );

    // The doubles are not hollow: a forged mutating request WITHOUT the CSRF
    // header is rejected (proving the CSRF guard is real).
    const status = await page.evaluate(async org => {
      const res = await fetch(`/api/v1/orgs/${org}/payment-methods`, { method: 'POST' });
      return res.status;
    }, ORG_ID);
    expect(status).toBe(403);
  });

  test('e2e_download_invoice_pdf: PDF download link resolves to a PDF document', async ({
    page,
  }) => {
    const state = makeState();
    await enablePlatform(page);
    await installBillingMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/billing');
    await expect(page.getByTestId('invoice-history-section')).toBeVisible();

    // Every row exposes a same-origin PDF link (pdfUrl was null → fallback URL).
    const firstLink = page.getByTestId('invoice-row').first().getByTestId('invoice-pdf-link');
    await expect(firstLink).toHaveAttribute('href', /\/invoices\/inv-3\/pdf$/);

    // Fetch the link target through the page (cookie-session origin) and confirm
    // the billing double served an actual PDF document.
    const href = await firstLink.getAttribute('href');
    expect(href).toBeTruthy();
    const result = await page.evaluate(async url => {
      const res = await fetch(url);
      return { status: res.status, ct: res.headers.get('content-type'), body: await res.text() };
    }, href!);
    expect(result.status).toBe(200);
    expect(result.ct).toContain('application/pdf');
    expect(result.body.startsWith('%PDF')).toBe(true);
    expect(state.events).toContain('pdf:inv-3');
  });

  test('e2e_current_period_summary: cost summary matches seat count + executor hours', async ({
    page,
  }) => {
    const state = makeState();
    await enablePlatform(page);
    await installBillingMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/billing');

    const section = page.getByTestId('current-period-section');
    await expect(section).toBeVisible();

    // Seats: 5 seats × $15.00/seat = $75.00.
    await expect(section.getByTestId('seat-detail')).toHaveText('5 seats × $15.00/seat');
    await expect(section.getByTestId('seat-total')).toHaveText('$75.00');

    // Executor breakdown: two machine classes with their hours + subtotals.
    const execRows = section.getByTestId('executor-row');
    await expect(execRows).toHaveCount(2);
    await expect(execRows.nth(0)).toContainText('small (2 vCPU)');
    await expect(execRows.nth(0)).toContainText('24.5 hrs');
    await expect(execRows.nth(0)).toContainText('$12.25');
    await expect(execRows.nth(1)).toContainText('large (8 vCPU)');
    await expect(execRows.nth(1)).toContainText('8 hrs');
    await expect(execRows.nth(1)).toContainText('$16.00');

    // Grand total re-derived from the line items: 7500 + 1225 + 1600 = $103.25.
    await expect(section.getByTestId('cost-total')).toHaveText('$103.25');
  });
});
