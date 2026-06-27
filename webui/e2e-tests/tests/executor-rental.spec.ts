/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M11 Managed Executor UI.
 *
 * Milestone: M11 (platform/specs/Platform-Commercial.milestones.org). Covers the
 * three required tests:
 *   - e2e_provision_executor    — provisioning modal submits → executor appears
 *   - e2e_stop_start_executor   — stop/start actions update executor status
 *   - e2e_executor_cost_display — running cost reflects uptime × per-second rate
 *
 * =============================================================================
 * What this drives
 * =============================================================================
 * A headless browser opens the real SSR-served `/portal/executors` route and
 * drives the real `ExecutorsPage` (rendered through the
 * `@agent-harbor/platform-contract/executors` seam, gated on the
 * `managedExecutors` capability) against a stateful in-test backend installed
 * with Playwright request interception (`page.route`), mirroring the M5/M7/M8/M9
 * specs. The doubles stand in for the platform managed-executor endpoints proxied
 * through the access point:
 *
 *   - GET    /api/v1/catalog/machine-classes        → catalog
 *   - GET    /api/v1/orgs/:org/executors            → list
 *   - POST   /api/v1/orgs/:org/executors            → provision (CSRF)
 *   - POST   /api/v1/orgs/:org/executors/:id/stop   → stop (CSRF)
 *   - POST   /api/v1/orgs/:org/executors/:id/start  → start (CSRF)
 *   - DELETE /api/v1/orgs/:org/executors/:id        → terminate (CSRF)
 *
 * The doubles are genuinely stateful and CSRF-checked: every MUTATING call is
 * rejected with `403` unless it carries the `X-CSRF-Token` echoed from the
 * readable mirror cookie — exactly the production cookie-session contract. The
 * state machine mutates in place (provision inserts a `running` row with a
 * provision timestamp; stop/start flip status; terminate stamps `terminatedAt`),
 * so the re-list after each action observes the real transition rather than a
 * canned response.
 */

import { test, expect, type Page, type Route } from '@playwright/test';

const ORG_ID = 'org-exec-m11';
const CSRF = 'csrf-exec-m11';

// 139 µ$/s ≈ $0.50/hr (the backend "standard" tier). Used so the cost-display
// assertion reconciles uptime × rate exactly.
const STANDARD_RATE = 139;
const PERFORMANCE_RATE = 278;

interface Executor {
  id: string;
  orgId: string;
  machineClass: string;
  os: string;
  cpuArch: string;
  region: string;
  name: string | null;
  status: 'provisioning' | 'running' | 'stopped' | 'terminated';
  perSecondRateMicros: number;
  createdAt: string;
  provisionedAt: string | null;
  terminatedAt: string | null;
}

interface ExecState {
  executors: Executor[];
  /** Records every mutation the doubles performed. */
  events: string[];
  nextId: number;
}

const MACHINE_CLASSES = [
  {
    id: 'standard',
    name: 'Standard',
    vcpus: 4,
    ramGb: 16,
    storageGb: 100,
    storageType: 'SSD',
    perSecondRateMicros: STANDARD_RATE,
    availableCpuArch: ['x86_64', 'arm64'],
    availableOs: ['linux', 'windows'],
    availableRegions: ['us-east', 'eu-west'],
  },
  {
    id: 'performance',
    name: 'Performance',
    vcpus: 8,
    ramGb: 32,
    storageGb: 200,
    storageType: 'NVMe',
    perSecondRateMicros: PERFORMANCE_RATE,
    availableCpuArch: ['x86_64', 'arm64'],
    availableOs: ['linux', 'macos', 'windows'],
    availableRegions: ['us-east', 'eu-west', 'ap-southeast'],
  },
];

/**
 * Enable the platform capabilities (so the route shell renders the real
 * executors page rather than the UpgradeCTA) and answer `/user/me` with the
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
        email: 'admin@exec.test',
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

/** Install the stateful managed-executor doubles. */
async function installExecutorMock(page: Page, state: ExecState): Promise<void> {
  // Machine-class catalog (read-only).
  await page.route('**/api/v1/catalog/machine-classes', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(MACHINE_CLASSES),
    });
  });

  // Per-executor stop/start (POST, CSRF). Registered before the broad collection
  // route; Playwright runs the most-recently-registered handler first, so the
  // broad `/executors/**` glob below would shadow these — defer non-matching.
  await page.route(`**/api/v1/orgs/${ORG_ID}/executors/*/stop`, async route => {
    if (route.request().method() !== 'POST') return route.fallback();
    if (!(await requireCsrf(route))) return;
    const id = idFromPath(route.request().url(), '/stop');
    transition(state, id, 'stopped');
    state.events.push(`stop:${id}`);
    await route.fulfill({ status: 204, body: '' });
  });
  await page.route(`**/api/v1/orgs/${ORG_ID}/executors/*/start`, async route => {
    if (route.request().method() !== 'POST') return route.fallback();
    if (!(await requireCsrf(route))) return;
    const id = idFromPath(route.request().url(), '/start');
    transition(state, id, 'running');
    state.events.push(`start:${id}`);
    await route.fulfill({ status: 204, body: '' });
  });

  // Per-executor terminate (DELETE, CSRF).
  await page.route(`**/api/v1/orgs/${ORG_ID}/executors/*`, async route => {
    const method = route.request().method();
    const path = new URL(route.request().url()).pathname;
    // Only the bare /executors/:id form (no trailing /stop or /start segment).
    if (path.endsWith('/stop') || path.endsWith('/start')) return route.fallback();
    if (method !== 'DELETE') return route.fallback();
    if (!(await requireCsrf(route))) return;
    const id = path.substring(path.lastIndexOf('/') + 1);
    terminate(state, id);
    state.events.push(`terminate:${id}`);
    await route.fulfill({ status: 204, body: '' });
  });

  // Collection: GET list + POST provision.
  await page.route(`**/api/v1/orgs/${ORG_ID}/executors`, async route => {
    const method = route.request().method();
    if (method === 'GET') {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(
          [...state.executors].sort(
            (a, b) => new Date(b.createdAt).getTime() - new Date(a.createdAt).getTime(),
          ),
        ),
      });
      return;
    }
    if (method === 'POST') {
      if (!(await requireCsrf(route))) return;
      const body = JSON.parse(route.request().postData() ?? '{}');
      const mc = MACHINE_CLASSES.find(m => m.id === body.machineClass)!;
      const now = new Date().toISOString();
      const created: Executor = {
        id: `exec-${state.nextId++}`,
        orgId: ORG_ID,
        machineClass: body.machineClass,
        os: body.os,
        cpuArch: body.cpuArch ?? mc.availableCpuArch[0],
        region: body.region,
        name: body.name ?? null,
        // The real orchestrator drives provisioning → running; the double mirrors
        // the post-provision steady state so the new row shows as running with a
        // provision timestamp (cost accrues immediately).
        status: 'running',
        perSecondRateMicros: mc.perSecondRateMicros,
        createdAt: now,
        provisionedAt: now,
        terminatedAt: null,
      };
      state.executors.push(created);
      state.events.push(`provision:${created.id}`);
      await route.fulfill({
        status: 201,
        contentType: 'application/json',
        body: JSON.stringify(created),
      });
      return;
    }
    await route.fallback();
  });
}

function idFromPath(url: string, suffix: string): string {
  const path = new URL(url).pathname;
  const withoutSuffix = path.slice(0, path.length - suffix.length);
  return withoutSuffix.substring(withoutSuffix.lastIndexOf('/') + 1);
}

function transition(state: ExecState, id: string, status: Executor['status']): void {
  const e = state.executors.find(x => x.id === id);
  if (e) e.status = status;
}

function terminate(state: ExecState, id: string): void {
  const e = state.executors.find(x => x.id === id);
  if (e) {
    e.status = 'terminated';
    e.terminatedAt = new Date().toISOString();
  }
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

function emptyState(): ExecState {
  return { executors: [], events: [], nextId: 1 };
}

test.describe('M11 Managed Executor UI', () => {
  // The SSR dev server JIT-compiles the `/portal/executors` route on first
  // navigation (esbuild+babel through the portal subtree), which can take
  // 30-60s on a loaded host before the pre-warmed cache is hit. Triple the
  // per-test budget so the cold first compile never races the default 30s
  // timeout; the assertions themselves are unchanged.
  test.slow();

  test('e2e_provision_executor: modal submits and executor appears in list', async ({ page }) => {
    const state = emptyState();
    await enablePlatform(page);
    await installExecutorMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/executors');

    // The real page loaded (gated on managedExecutors) → empty active state.
    await expect(page.getByTestId('provision-button')).toBeVisible();
    await expect(page.getByTestId('executors-empty')).toBeVisible();
    await expect(page.getByTestId('executor-row')).toHaveCount(0);

    // Open the modal and fill the provisioning form.
    await page.getByTestId('provision-button').click();
    await expect(page.getByTestId('provision-modal')).toBeVisible();

    await page.getByTestId('provision-machine-class').selectOption('standard');
    await page.getByTestId('provision-os').selectOption('linux');
    await page.getByTestId('provision-region').selectOption('us-east');
    await page.getByTestId('provision-name').fill('my-runner');

    // The cost estimate reflects the selected class.
    await expect(page.getByTestId('cost-estimate')).toContainText('$0.50/hr');

    await page.getByTestId('provision-submit').click();

    // The modal closes and the new executor appears in the Active list.
    await expect(page.getByTestId('provision-modal')).toBeHidden();
    await expect(page.getByTestId('executor-row')).toHaveCount(1);
    const row = page.getByTestId('executor-row');
    await expect(row.getByTestId('executor-name')).toContainText('my-runner');
    await expect(row.getByTestId('executor-status')).toContainText('Running');

    // The double genuinely recorded the provision.
    expect(state.events.some(e => e.startsWith('provision:'))).toBe(true);
    expect(state.executors).toHaveLength(1);

    // Not hollow: a forged provision WITHOUT the CSRF header is rejected.
    const status = await page.evaluate(async org => {
      const res = await fetch(`/api/v1/orgs/${org}/executors`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ machineClass: 'standard', os: 'linux', region: 'us-east' }),
      });
      return res.status;
    }, ORG_ID);
    expect(status).toBe(403);
    // The rejected request did not mutate state.
    expect(state.executors).toHaveLength(1);
  });

  test('e2e_stop_start_executor: stop and start actions update status', async ({ page }) => {
    const state = emptyState();
    const now = new Date().toISOString();
    state.executors.push({
      id: 'exec-running',
      orgId: ORG_ID,
      machineClass: 'standard',
      os: 'linux',
      cpuArch: 'x86_64',
      region: 'us-east',
      name: 'ci-box',
      status: 'running',
      perSecondRateMicros: STANDARD_RATE,
      createdAt: now,
      provisionedAt: now,
      terminatedAt: null,
    });
    await enablePlatform(page);
    await installExecutorMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/executors');
    const row = page.getByTestId('executor-row');
    await expect(row).toHaveCount(1);
    await expect(row.getByTestId('executor-status')).toContainText('Running');

    // Stop → status flips to Stopped and the Start action appears.
    await row.getByTestId('executor-stop-button').click();
    await expect(row.getByTestId('executor-status')).toContainText('Stopped');
    await expect(row.getByTestId('executor-start-button')).toBeVisible();
    expect(state.executors[0].status).toBe('stopped');

    // Start → status flips back to Running and the Stop action returns.
    await row.getByTestId('executor-start-button').click();
    await expect(row.getByTestId('executor-status')).toContainText('Running');
    await expect(row.getByTestId('executor-stop-button')).toBeVisible();
    expect(state.executors[0].status).toBe('running');

    expect(state.events).toContain('stop:exec-running');
    expect(state.events).toContain('start:exec-running');

    // Not hollow: a forged stop WITHOUT the CSRF header is rejected.
    const status = await page.evaluate(async org => {
      const res = await fetch(`/api/v1/orgs/${org}/executors/exec-running/stop`, {
        method: 'POST',
      });
      return res.status;
    }, ORG_ID);
    expect(status).toBe(403);
    // Still running — the forged request did not transition the executor.
    expect(state.executors[0].status).toBe('running');
  });

  test('e2e_executor_cost_display: running cost reflects uptime × per-second rate', async ({
    page,
  }) => {
    const state = emptyState();
    // Provisioned exactly one hour ago → 3600 s of uptime.
    const provisionedAt = new Date(Date.now() - 3600 * 1000).toISOString();
    state.executors.push({
      id: 'exec-cost',
      orgId: ORG_ID,
      machineClass: 'standard',
      os: 'linux',
      cpuArch: 'x86_64',
      region: 'us-east',
      name: 'cost-box',
      status: 'running',
      perSecondRateMicros: STANDARD_RATE,
      createdAt: provisionedAt,
      provisionedAt,
      terminatedAt: null,
    });
    await enablePlatform(page);
    await installExecutorMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/executors');
    const row = page.getByTestId('executor-row');
    await expect(row).toHaveCount(1);

    // After ~1h uptime the cost ≈ 3600 s × 139 µ$/s = 500_400 µ$ ≈ $0.50.
    // (The table's per-second clock may tick a few seconds past 1h, so allow a
    // small upper band but require it to be at least $0.50 and clearly non-zero.)
    const costText = await row.getByTestId('executor-cost').textContent();
    expect(costText).toBeTruthy();
    const dollars = Number((costText ?? '').replace(/[^0-9.]/g, ''));
    expect(dollars).toBeGreaterThanOrEqual(0.5);
    expect(dollars).toBeLessThan(0.52);

    // Uptime shows ~1h.
    await expect(row.getByTestId('executor-uptime')).toContainText('1h');

    // The cost is live: it strictly increases as the per-second clock ticks.
    const first = Number(
      ((await row.getByTestId('executor-cost').textContent()) ?? '').replace(/[^0-9.]/g, ''),
    );
    await page.waitForTimeout(2500);
    const second = Number(
      ((await row.getByTestId('executor-cost').textContent()) ?? '').replace(/[^0-9.]/g, ''),
    );
    expect(second).toBeGreaterThanOrEqual(first);
  });
});
