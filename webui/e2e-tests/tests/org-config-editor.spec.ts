/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: CFG5 org/people/grants configuration editor (Configuration-System
 * Reform).
 *
 * Verification test: `e2e_webui_org_editor_edits_org_grants` — editing
 * roles/people/grants in the commercial WebUI updates the org/team `org`
 * configuration fragment (and thus the resolved authority, since the write pins
 * `org.*` at the org/team layer).
 *
 * =============================================================================
 * What this drives
 * =============================================================================
 * A headless browser opens the real SSR-served `/portal/org-config` route and
 * drives the real `OrgConfigEditorPage` (rendered through the
 * `@agent-harbor/platform-contract/settings` seam) against a stateful in-test
 * backend installed with Playwright request interception (`page.route`),
 * mirroring the M13 org-settings spec. The wire shapes match the CFG5 backend
 * handlers (`platform/crates/ah-platform-api/src/org_config_handlers.rs`):
 *
 *   - GET /api/v1/orgs/:org/config/org-fragment  → OrgFragmentResponse
 *   - PUT /api/v1/orgs/:org/config/org-fragment  → updated OrgFragmentResponse
 *
 * The double is genuinely stateful: PUT validates optimistic concurrency
 * (`expectedVersion`), bumps `version`, and pins `org` — the same contract the
 * Rust endpoint enforces. Every mutating call is rejected `403` unless it
 * carries the `X-CSRF-Token` echoed from the readable mirror cookie (the
 * production cookie-session contract).
 */

import { test, expect, type Page, type Route } from '@playwright/test';

const ORG_ID = 'org-cfg5';
const CSRF = 'csrf-cfg5';

interface FragmentState {
  org: Record<string, unknown>;
  version: number;
  enforced: string[];
  updatedBy?: string;
  updatedAt?: string;
  /** Records the accepted writes for end-to-end assertions. */
  events: string[];
}

function baseState(): FragmentState {
  return {
    org: {
      name: 'Metacraft Labs',
      roles: [{ id: 'founder', grants: ['*'] }],
      people: [{ id: 'zahary', name: 'Zahary Karadjov', roles: ['founder'] }],
    },
    version: 1,
    enforced: ['org'],
    updatedBy: 'admin',
    updatedAt: '2026-07-23T10:00:00Z',
    events: [],
  };
}

/** Enable platform capabilities (with orgAccess) + answer `/user/me`. */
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
        orgAccess: true,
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
        email: 'admin@metacraft.test',
        name: 'Ada Admin',
        orgId: ORG_ID,
        orgRole: 'owner',
      }),
    });
  });
}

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

function fragmentBody(state: FragmentState) {
  return {
    org: state.org,
    version: state.version,
    enforced: state.enforced,
    updatedBy: state.updatedBy,
    updatedAt: state.updatedAt,
  };
}

/** Install the stateful org-fragment double. */
async function installFragmentBackend(page: Page, state: FragmentState): Promise<void> {
  await page.route(`**/api/v1/orgs/${ORG_ID}/config/org-fragment`, async route => {
    const method = route.request().method();
    if (method === 'GET') {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(fragmentBody(state)),
      });
      return;
    }
    if (method === 'PUT') {
      if (!(await requireCsrf(route))) return;
      const payload = JSON.parse(route.request().postData() ?? '{}');
      // Optimistic concurrency, exactly like the Rust endpoint.
      if (payload.expectedVersion !== undefined && payload.expectedVersion !== state.version) {
        await route.fulfill({
          status: 409,
          contentType: 'application/json',
          body: JSON.stringify({ error: 'conflict', message: 'org fragment version conflict' }),
        });
        return;
      }
      state.org = payload.org;
      state.version += 1;
      state.enforced = ['org'];
      state.updatedBy = 'u-admin';
      state.events.push(`put:v${state.version}`);
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(fragmentBody(state)),
      });
      return;
    }
    await route.continue();
  });
}

/** Seed the readable CSRF mirror cookie so the client echoes it on mutations. */
async function seedCsrfCookie(page: Page, baseURL: string | undefined): Promise<void> {
  const url = new URL(baseURL ?? 'http://localhost:3000');
  // Use the explicit domain/path/secure form (mirroring the M13 org-settings
  // spec) rather than the `url` form: Chromium's CDP `Storage.setCookies`
  // rejects a `__Host-`-prefixed cookie supplied via `url` on an http origin
  // ("Invalid cookie fields"), because the `__Host-` prefix mandates
  // `secure: true`. Setting `secure` explicitly with a bare domain/path is
  // accepted over the http SSR harness and still satisfies the client's
  // readable-mirror CSRF contract.
  await page.context().addCookies([
    {
      name: '__Host-ah_csrf',
      value: CSRF,
      domain: url.hostname,
      path: '/',
      secure: true,
      sameSite: 'Lax',
    },
  ]);
}

test.describe('CFG5 org/people/grants editor', () => {
  test('e2e_webui_org_editor_edits_org_grants', async ({ page, baseURL }) => {
    const state = baseState();
    await enablePlatform(page);
    await installFragmentBackend(page, state);
    await seedCsrfCookie(page, baseURL);

    await page.goto('/portal/org-config');

    // The editor loads the roster: the founder role is present.
    await expect(page.getByTestId('org-config-editor')).toBeVisible();
    await expect(page.getByTestId('role-id-input').first()).toHaveValue('founder');

    // Add a new role with a grant.
    await page.getByTestId('add-role-button').click();
    const roleIds = page.getByTestId('role-id-input');
    const roleGrants = page.getByTestId('role-grants-input');
    await roleIds.last().fill('product-owner');
    await roleGrants.last().fill('task.create, product.decision');

    // Add a new person bound to the new role.
    await page.getByTestId('add-person-button').click();
    await page.getByTestId('person-id-input').last().fill('ada');
    await page.getByTestId('person-name-input').last().fill('Ada Admin');
    await page.getByTestId('person-roles-input').last().fill('product-owner');

    // Save — the write goes to the org fragment and bumps the version.
    await page.getByTestId('save-org-config-button').click();
    await expect(page.getByTestId('org-config-save-success')).toBeVisible();

    // The fragment now carries the edited roster (authority source), version 2.
    expect(state.version).toBe(2);
    expect(state.events).toContain('put:v2');
    const roles = (state.org.roles as Array<{ id: string }>).map(r => r.id);
    expect(roles).toContain('product-owner');
    const people = (state.org.people as Array<{ id: string }>).map(p => p.id);
    expect(people).toContain('ada');
    // The write pinned org.* at the org/team layer (authority is now authoritative).
    expect(state.enforced).toContain('org');
  });
});
