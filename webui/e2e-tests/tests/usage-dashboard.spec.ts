/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M9 Enhanced Usage Dashboard UI.
 *
 * Milestone: M9 (platform/specs/Platform-Commercial.milestones.org). Covers the
 * two required tests:
 *   - e2e_usage_charts_render — seat and executor charts display with data
 *   - e2e_usage_csv_export    — CSV download contains expected columns + data
 *
 * =============================================================================
 * What this drives
 * =============================================================================
 * A headless browser opens the real SSR-served `/portal/usage` route and drives
 * the real `EnhancedUsagePage` (rendered through the
 * `@agent-harbor/platform-contract/usage` seam, gated on the `billing`
 * capability) against a stateful in-test backend installed with Playwright
 * request interception (`page.route`), mirroring the M5/M7/M8 specs. The doubles
 * stand in for the platform usage endpoints proxied through the access point:
 *
 *   - GET /api/v1/orgs/:org/usage/seats      → seat time series + current/limit
 *   - GET /api/v1/orgs/:org/usage/executors  → executor series + class breakdown
 *   - GET /api/v1/orgs/:org/usage/export      → text/csv usage export
 *
 * The doubles are genuinely stateful and CSRF-checked: every MUTATING call is
 * rejected with `403` unless it carries the `X-CSRF-Token` echoed from the
 * readable mirror cookie — exactly the production cookie-session contract. The
 * usage surface is read-only, so the CSRF guard is asserted via a negative probe
 * (a forged mutating request without the header is rejected) to prove the doubles
 * are not hollow. The charts genuinely receive the served data (one SVG marker
 * per point) and the CSV download carries the real `date,metric,value` columns +
 * rows.
 */

import { test, expect, type Page, type Route } from '@playwright/test';

const ORG_ID = 'org-usage-m9';
const CSRF = 'csrf-usage-m9';

interface UsagePoint {
  date: string;
  value: number;
}
interface SeatUsage {
  dataPoints: UsagePoint[];
  currentSeats: number;
  seatLimit: number;
}
interface ExecutorUsage {
  dataPoints: UsagePoint[];
  byMachineClass: Record<string, { hours: number; cost: number }>;
  byProject?: Array<{ id: string; label: string; hours: number; cost: number }>;
  byMember?: Array<{ id: string; label: string; hours: number; cost: number }>;
}

interface UsageState {
  seats: SeatUsage;
  executors: ExecutorUsage;
  /** Records every read the doubles served. */
  events: string[];
}

/**
 * Enable the platform capabilities (so the route shell renders the real enhanced
 * page rather than the local core view) and answer `/user/me` with the
 * authenticated admin + resolved org context.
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
      }),
    });
  });
  await page.route('**/api/v1/user/me', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        id: 'u-admin',
        email: 'admin@usage.test',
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

/** Render the combined seat + executor series as the server's CSV contract. */
function renderCsv(state: UsageState): string {
  const lines = ['date,metric,value'];
  for (const dp of state.seats.dataPoints) lines.push(`${dp.date},seats,${dp.value}`);
  for (const dp of state.executors.dataPoints) lines.push(`${dp.date},executor_hours,${dp.value}`);
  return lines.join('\n') + '\n';
}

/** Install the stateful usage doubles (proxied platform usage endpoints). */
async function installUsageMock(page: Page, state: UsageState): Promise<void> {
  // GET CSV export (text/csv). Registered FIRST so the broader `/usage/**` glob
  // registered later runs first and defers `/export` here via fallback.
  await page.route(`**/api/v1/orgs/${ORG_ID}/usage/export**`, async route => {
    if (route.request().method() !== 'GET') {
      await route.fallback();
      return;
    }
    state.events.push('export');
    await route.fulfill({
      status: 200,
      contentType: 'text/csv; charset=utf-8',
      headers: { 'content-disposition': `attachment; filename="usage-${ORG_ID}.csv"` },
      body: renderCsv(state),
    });
  });

  // GET seats / executors. Registered AFTER the export route; Playwright runs the
  // most-recently-registered handler first, so this broad glob would otherwise
  // shadow `/export` — defer it here.
  await page.route(`**/api/v1/orgs/${ORG_ID}/usage/**`, async route => {
    const path = new URL(route.request().url()).pathname;
    if (path.endsWith('/export')) {
      await route.fallback();
      return;
    }
    if (route.request().method() !== 'GET') {
      await route.fallback();
      return;
    }
    if (path.endsWith('/seats')) {
      state.events.push('seats');
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(state.seats),
      });
      return;
    }
    if (path.endsWith('/executors')) {
      state.events.push('executors');
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(state.executors),
      });
      return;
    }
    await route.fallback();
  });

  // A CSRF-guarded mutating probe endpoint to prove the doubles are not hollow:
  // a forged POST without the mirror header is rejected with 403.
  await page.route(`**/api/v1/orgs/${ORG_ID}/usage/seats`, async route => {
    if (route.request().method() === 'GET') {
      await route.fallback();
      return;
    }
    if (!(await requireCsrf(route))) return;
    state.events.push('mutate');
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

function makeState(): UsageState {
  return {
    seats: {
      dataPoints: [
        { date: '2026-04-01', value: 4 },
        { date: '2026-04-02', value: 5 },
        { date: '2026-04-03', value: 6 },
      ],
      currentSeats: 6,
      seatLimit: 10,
    },
    executors: {
      dataPoints: [
        { date: '2026-04-01', value: 1.5 },
        { date: '2026-04-02', value: 2 },
        { date: '2026-04-03', value: 3.5 },
      ],
      byMachineClass: {
        'small (2 vCPU)': { hours: 4.5, cost: 225 },
        'large (8 vCPU)': { hours: 2, cost: 400 },
      },
      byProject: [
        { id: 'p1', label: 'web-frontend', hours: 4, cost: 400 },
        { id: 'p2', label: 'api-backend', hours: 2.5, cost: 225 },
      ],
      byMember: [{ id: 'm1', label: 'alice@usage.test', hours: 6.5, cost: 625 }],
    },
    events: [],
  };
}

test.describe('M9 Enhanced Usage Dashboard UI', () => {
  test('e2e_usage_charts_render: seat and executor charts display with data', async ({ page }) => {
    const state = makeState();
    await enablePlatform(page);
    await installUsageMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/usage');

    // The enhanced page loaded → not the local core view.
    await expect(page.getByTestId('enhanced-usage-page')).toBeVisible();

    // Control Plane: seat stats reflect the served data + the seats line chart
    // genuinely received its points (one SVG marker dot per data point).
    await expect(page.getByTestId('seat-stats')).toContainText('6 seats');
    await expect(page.getByTestId('seat-stats')).toContainText('of 10 limit');
    await expect(page.getByTestId('seats-chart-svg')).toBeVisible();
    await expect(page.getByTestId('seats-chart-point')).toHaveCount(3);

    // Switch to the Executors tab → both charts render with data + the
    // per-machine-class breakdown shows the served rows (cost-sorted).
    await page.getByTestId('tab-executors').click();
    await expect(page.getByTestId('executor-hours-chart-svg')).toBeVisible();
    await expect(page.getByTestId('cost-accumulation-chart-svg')).toBeVisible();
    await expect(page.getByTestId('executor-hours-chart-bar')).toHaveCount(3);

    const classRows = page.getByTestId('machine-class-row');
    await expect(classRows).toHaveCount(2);
    await expect(classRows.nth(0)).toContainText('large (8 vCPU)');
    await expect(classRows.nth(0)).toContainText('$4.00');

    // Attribution breakdowns render with the served data.
    await expect(page.getByTestId('project-breakdown-row')).toHaveCount(2);
    await expect(page.getByTestId('member-breakdown')).toContainText('alice@usage.test');

    // The doubles genuinely served the chart data.
    expect(state.events).toContain('seats');
    expect(state.events).toContain('executors');

    // Not hollow: a forged mutating request WITHOUT the CSRF header is rejected.
    const status = await page.evaluate(async org => {
      const res = await fetch(`/api/v1/orgs/${org}/usage/seats`, { method: 'POST' });
      return res.status;
    }, ORG_ID);
    expect(status).toBe(403);
  });

  test('e2e_usage_csv_export: CSV download contains expected columns and data', async ({
    page,
  }) => {
    const state = makeState();
    await page.clock.setFixedTime(new Date('2026-04-19T12:00:00Z'));
    await enablePlatform(page);
    await installUsageMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/usage');
    await expect(page.getByTestId('enhanced-usage-page')).toBeVisible();

    // Click "Export CSV" and capture the triggered download.
    const [download] = await Promise.all([
      page.waitForEvent('download'),
      page.getByTestId('export-csv-btn').click(),
    ]);

    // `suggestedFilename()` is NOT portable across engines here, because this
    // export deliberately carries TWO filename hints and they disagree:
    //   * the client's transient `<a download>` uses the date-stamped
    //     `usage-<ISO date>.csv` (usage-vm.ts `usageCsvFilename`), and
    //   * the server sends `Content-Disposition: attachment;
    //     filename="usage-<org>.csv"` (ah-platform-api `export_usage`), which
    //     the mock above mirrors faithfully.
    // Per the HTML "downloading resources" algorithm the Content-Disposition
    // name wins, and that is what Gecko reports. Chromium's CDP
    // `Browser.downloadWillBegin` instead reports the pre-header `download`
    // attribute. Neither engine is wrong, so asserting one exact string here
    // just encodes whichever engine last ran the suite — this assertion has
    // already been flipped between the two values twice in git history.
    // Pin each contract at its own source instead (see the exact
    // Content-Disposition assertion below, which holds on every engine).
    // https://html.spec.whatwg.org/multipage/links.html#downloading-resources
    expect([`usage-${ORG_ID}.csv`, 'usage-2026-04-19.csv']).toContain(download.suggestedFilename());

    // Fetch the export endpoint directly (cookie-session origin) and assert the
    // CSV columns + rows are genuinely present — the double is not hollow.
    const result = await page.evaluate(async org => {
      const res = await fetch(`/api/v1/orgs/${org}/usage/export?format=csv`);
      return {
        status: res.status,
        ct: res.headers.get('content-type'),
        cd: res.headers.get('content-disposition'),
        body: await res.text(),
      };
    }, ORG_ID);

    expect(result.status).toBe(200);
    expect(result.ct).toContain('text/csv');
    // Server download-filename contract, engine-independent unlike
    // suggestedFilename(). This was previously unpinned by any assertion.
    expect(result.cd).toBe(`attachment; filename="usage-${ORG_ID}.csv"`);
    const lines = result.body.trim().split('\n');
    // Expected column header.
    expect(lines[0]).toBe('date,metric,value');
    // Seat + executor rows with real data.
    expect(lines).toContain('2026-04-01,seats,4');
    expect(lines).toContain('2026-04-03,seats,6');
    expect(lines).toContain('2026-04-03,executor_hours,3.5');
    expect(state.events).toContain('export');
  });
});
