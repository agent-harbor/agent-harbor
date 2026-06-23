/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M13 Organization Settings UI.
 *
 * Milestone: M13 (platform/specs/Platform-Commercial.milestones.org). Covers the
 * two required tests:
 *   - e2e_update_org_settings   — name + default settings saved correctly
 *   - e2e_delete_organization   — type-to-confirm starts a deletion JOB (not an
 *                                 instant delete); the UI shows the irreversible
 *                                 cutover point, retained categories, any
 *                                 operator-action failures, and when deletion is
 *                                 actually complete
 *
 * =============================================================================
 * What this drives
 * =============================================================================
 * A headless browser opens the real SSR-served `/portal/settings` route and
 * drives the real `OrgSettingsPage` (rendered through the
 * `@agent-harbor/platform-contract/settings` seam) against a stateful in-test
 * backend installed with Playwright request interception (`page.route`),
 * mirroring the M5 team spec. The wire shapes match the M13 backend handlers
 * (`platform/crates/ah-platform-api/src/org_handlers.rs` +
 * `org_deletion.rs`):
 *
 *   - GET    /api/v1/orgs/:org                       → OrgSettings
 *   - PATCH  /api/v1/orgs/:org                       → updated OrgSettings
 *   - DELETE /api/v1/orgs/:org                       → 202 + OrgDeletionJob
 *   - GET    /api/v1/orgs/:org/deletion/:job         → OrgDeletionJob
 *
 * The doubles are genuinely stateful and every MUTATING call is rejected with
 * `403` unless it carries the `X-CSRF-Token` echoed from the readable mirror
 * cookie — exactly the production cookie-session contract. The DELETE double
 * returns a COMPLETED deletion job (the backend runs the saga synchronously),
 * so the UI renders the saga's account: the irreversible cutover, the retained
 * evidence categories, and completion — proving deletion is a JOB, not "rows
 * disappeared".
 */

import { test, expect, type Page } from '@playwright/test';

const ORG_ID = 'org-settings-m13';
const ORG_SLUG = 'acme-m13';
const CSRF = 'csrf-settings-m13';

interface SettingsState {
  name: string;
  slug: string;
  plan: string;
  createdAt: string;
  logoUrl?: string;
  defaults: Record<string, unknown>;
  /** Records every mutation the doubles accepted, for end-to-end assertions. */
  events: string[];
}

function baseState(): SettingsState {
  return {
    name: 'Acme M13',
    slug: ORG_SLUG,
    plan: 'team',
    createdAt: '2025-01-15T10:00:00Z',
    logoUrl: undefined,
    defaults: {},
    events: [],
  };
}

/** Enable platform capabilities + answer `/user/me` with the org context. */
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
        id: 'u-owner',
        email: 'owner@acme.test',
        name: 'Olive Owner',
        orgId: ORG_ID,
        orgRole: 'owner',
      }),
    });
  });
}

/** Reject a mutating call that does not carry the CSRF mirror header. */
async function requireCsrf(route: import('@playwright/test').Route): Promise<boolean> {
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

function settingsBody(state: SettingsState) {
  return {
    id: ORG_ID,
    name: state.name,
    slug: state.slug,
    plan: state.plan,
    createdAt: state.createdAt,
    ...(state.logoUrl ? { logoUrl: state.logoUrl } : {}),
    defaults: state.defaults,
  };
}

/** A COMPLETED deletion job, as the synchronous backend saga returns. */
function completedJob() {
  return {
    id: 'del-job-1',
    orgId: ORG_ID,
    orgSlug: ORG_SLUG,
    state: 'completed',
    pastCutover: true,
    cutoverAt: '2026-06-23T10:05:00.000Z',
    retainedCategories: ['admin_audit_log', 'usage_ledger', 'invoices'],
    failures: [],
    completed: true,
    completedAt: '2026-06-23T10:06:00.000Z',
  };
}

/** Install the stateful org-settings + deletion doubles for the org. */
async function installSettingsMock(page: Page, state: SettingsState): Promise<void> {
  // Deletion status (more specific path must be registered before the bare org
  // route so it wins).
  await page.route(`**/api/v1/orgs/${ORG_ID}/deletion/**`, async route => {
    if (route.request().method() !== 'GET') {
      await route.fallback();
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(completedJob()),
    });
  });

  await page.route(`**/api/v1/orgs/${ORG_ID}`, async route => {
    const method = route.request().method();
    if (method === 'GET') {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(settingsBody(state)),
      });
      return;
    }
    if (method === 'PATCH') {
      if (!(await requireCsrf(route))) return;
      const body = JSON.parse(route.request().postData() ?? '{}');
      if (typeof body.name === 'string') state.name = body.name;
      if (typeof body.logoUrl === 'string') {
        state.logoUrl = body.logoUrl || undefined;
      }
      if (body.defaults && typeof body.defaults === 'object') {
        state.defaults = { ...state.defaults, ...body.defaults };
      }
      state.events.push(`update:${state.name}:${JSON.stringify(state.defaults)}`);
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(settingsBody(state)),
      });
      return;
    }
    if (method === 'DELETE') {
      if (!(await requireCsrf(route))) return;
      const body = JSON.parse(route.request().postData() ?? '{}');
      // The backend validates the type-to-confirm slug before enqueuing a job.
      if (body.confirmSlug !== state.slug) {
        await route.fulfill({
          status: 400,
          contentType: 'application/json',
          body: JSON.stringify({
            error: 'bad_request',
            message: 'Confirmation slug does not match the organization slug',
          }),
        });
        return;
      }
      state.events.push(`delete:${body.confirmSlug}`);
      // Deletion is a JOB: return 202 + the completed saga status.
      await route.fulfill({
        status: 202,
        contentType: 'application/json',
        body: JSON.stringify(completedJob()),
      });
      return;
    }
    await route.fallback();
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

test.describe('M13 Organization Settings', () => {
  test('e2e_update_org_settings: name and default settings are saved correctly', async ({
    page,
  }) => {
    const state = baseState();
    await enablePlatform(page);
    await installSettingsMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/settings');

    // The settings loaded → the real OrgSettingsPage rendered (not the UpgradeCTA).
    await expect(page.getByTestId('org-name-input')).toHaveValue('Acme M13');

    // Edit the name + a default setting, then save.
    await page.getByTestId('org-name-input').fill('Acme Renamed');
    await page.getByTestId('default-region-input').fill('eu-west-1');
    await page.getByTestId('auto-stop-input').fill('45');
    await page.getByTestId('save-settings-button').click();

    // The double recorded the CSRF-authenticated PATCH with name + defaults...
    await expect
      .poll(() => state.events.find(e => e.startsWith('update:')))
      .toContain('Acme Renamed');
    expect(state.name).toBe('Acme Renamed');
    expect(state.defaults).toMatchObject({ defaultRegion: 'eu-west-1', autoStopMinutes: 45 });

    // ...and the UI confirms the save.
    await expect(page.getByTestId('save-success')).toBeVisible();
    await expect(page.getByTestId('org-name-input')).toHaveValue('Acme Renamed');
  });

  test('e2e_delete_organization: type-to-confirm starts a deletion JOB and the UI shows the saga status', async ({
    page,
  }) => {
    const state = baseState();
    await enablePlatform(page);
    await installSettingsMock(page, state);
    await seedCsrfCookie(page);

    await page.goto('/portal/settings');
    await expect(page.getByTestId('org-name-input')).toHaveValue('Acme M13');

    // Open the danger-zone delete modal.
    await page.getByTestId('delete-org-button').click();
    const dialog = page.getByRole('dialog', { name: 'Delete Organization' });
    await expect(dialog).toBeVisible();

    // The confirm button is gated until the slug matches exactly (type-to-confirm).
    await expect(page.getByTestId('delete-confirm-button')).toBeDisabled();
    await page.getByTestId('delete-confirm-input').fill('wrong');
    await expect(page.getByTestId('delete-confirm-button')).toBeDisabled();
    await page.getByTestId('delete-confirm-input').fill(ORG_SLUG);
    await expect(page.getByTestId('delete-confirm-button')).toBeEnabled();

    // Start the deletion → a JOB.
    await page.getByTestId('delete-confirm-button').click();

    // The double recorded the CSRF-authenticated DELETE (which returned 202).
    await expect.poll(() => state.events).toContain(`delete:${ORG_SLUG}`);

    // The UI shows the saga STATUS, not "rows disappeared":
    const status = page.getByTestId('deletion-status');
    await expect(status).toBeVisible();
    // - the per-step progress checklist
    await expect(page.getByTestId('deletion-steps')).toBeVisible();
    // - the irreversible cutover point
    await expect(page.getByTestId('deletion-cutover')).toContainText(/point of no return/i);
    // - the retained evidence categories
    await expect(page.getByTestId('deletion-retained')).toContainText('Audit log');
    await expect(page.getByTestId('deletion-retained')).toContainText('Invoices');
    // - and when deletion is actually complete
    await expect(page.getByTestId('deletion-complete')).toBeVisible();
    // No operator-action failures in the happy path.
    await expect(page.getByTestId('deletion-failures')).toHaveCount(0);
  });
});
