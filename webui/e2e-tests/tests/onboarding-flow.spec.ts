/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M3 onboarding flow — new user signs up, creates an org, chooses the free
 * plan, and reaches the dashboard.
 *
 * Milestone: M3, test_name `e2e_onboarding_flow`
 *   (platform/specs/Platform-Commercial.milestones.org).
 *
 *   "New user signs up, creates org, chooses free plan, reaches dashboard."
 *
 * =============================================================================
 * What this drives
 * =============================================================================
 * A headless browser opens the real SSR-served routes and walks the whole
 * onboarding journey against a stateful in-test backend installed with Playwright
 * request interception (`page.route`), mirroring the M2 auth specs. The SSR app
 * (port 3002) is the real WebUI; the M1/M3 endpoints are served by an in-test
 * double whose wire shapes match
 * `platform/crates/ah-platform-api/src/{auth_handlers,org_handlers}.rs`.
 *
 *   1. Enable the `auth`/`teams`/`billing` capabilities (so the route shells
 *      render the real wizard rather than the local-mode UpgradeCTA), and gate
 *      `/user/me` on the session state.
 *   2. Sign up + verify + browser cookie-session sign-in (the M2 flow, condensed
 *      here to reach the authenticated state the onboarding wizard requires).
 *   3. At /onboarding: create the org (POST /api/v1/orgs → the org auto-creates
 *      its tenant; the double asserts the CSRF header rides the cookie session),
 *      choose the FREE plan, finish → land on /portal (the dashboard).
 *
 * The doubles are genuinely stateful: the org cannot be created until the
 * session is issued, and the dashboard only renders once `/user/me` reports the
 * authenticated user — so reaching the dashboard proves the full flow ran.
 */

import { test, expect, type Page } from '@playwright/test';

const EMAIL = 'founder@agent-harbor.test';
const PASSWORD = 'Sup3rSecret!';
const NAME = 'Founder';
const VERIFY_TOKEN = 'verify-token-m3-abc';
const ORG_NAME = 'Acme Corp';
const ORG_SLUG = 'acme-corp';

interface OnboardingMock {
  signedUp: boolean;
  verified: boolean;
  sessionIssued: boolean;
  orgCreated: boolean;
  createdPlan: string | null;
}

/** Capabilities + `/user/me` gated on the session state. */
async function enablePlatform(page: Page, state: { sessionIssued: boolean }): Promise<void> {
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
    if (!state.sessionIssued) {
      await route.fulfill({ status: 401, contentType: 'application/json', body: '{}' });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ id: 'u-founder', email: EMAIL, name: NAME }),
    });
  });
}

/** Install the stateful M1 auth + M3 org doubles. Returns the shared state. */
async function installMock(page: Page): Promise<OnboardingMock> {
  const state: OnboardingMock = {
    signedUp: false,
    verified: false,
    sessionIssued: false,
    orgCreated: false,
    createdPlan: null,
  };

  await page.route('**/api/v1/auth/signup', async route => {
    state.signedUp = true;
    await route.fulfill({
      status: 201,
      contentType: 'application/json',
      body: JSON.stringify({ userId: 'u-founder', message: 'Verification email sent' }),
    });
  });

  await page.route('**/api/v1/auth/verify-email/**', async route => {
    const token = new URL(route.request().url()).pathname.split('/').pop();
    if (token !== VERIFY_TOKEN || !state.signedUp) {
      await route.fulfill({
        status: 400,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'bad_request', message: 'Invalid verification token' }),
      });
      return;
    }
    state.verified = true;
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ message: 'Email verified successfully' }),
    });
  });

  await page.route('**/api/v1/auth/signin', async route => {
    const body = JSON.parse(route.request().postData() ?? '{}');
    expect(body.clientType).toBe('browser');
    if (!state.verified || body.email !== EMAIL || body.password !== PASSWORD) {
      await route.fulfill({
        status: 401,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'unauthorized', message: 'Invalid credentials' }),
      });
      return;
    }
    state.sessionIssued = true;
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      headers: {
        'set-cookie':
          '__Host-ah_session=sess-onb; Path=/; Secure; HttpOnly; SameSite=Lax, ' +
          '__Host-ah_csrf=csrf-onb; Path=/; Secure; SameSite=Lax',
      },
      body: JSON.stringify({ user: { id: 'u-founder', email: EMAIL, name: NAME } }),
    });
  });

  // POST /api/v1/orgs — the org auto-creates its tenant. Requires the cookie
  // session AND the CSRF header echoed from the readable mirror cookie (the
  // production router CSRF-gates this mutating cookie-session call).
  await page.route('**/api/v1/orgs', async route => {
    if (route.request().method() !== 'POST') {
      await route.fallback();
      return;
    }
    const csrf = route.request().headers()['x-csrf-token'];
    if (!state.sessionIssued || csrf !== 'csrf-onb') {
      await route.fulfill({
        status: 403,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'forbidden', message: 'CSRF check failed' }),
      });
      return;
    }
    const body = JSON.parse(route.request().postData() ?? '{}');
    expect(body.name).toBe(ORG_NAME);
    expect(body.slug).toBe(ORG_SLUG);
    state.orgCreated = true;
    state.createdPlan = body.plan ?? null;
    await route.fulfill({
      status: 201,
      contentType: 'application/json',
      body: JSON.stringify({
        id: 'org-acme',
        name: body.name,
        slug: body.slug,
        plan: body.plan ?? 'free',
        createdAt: '2026-06-22T00:00:00.000Z',
      }),
    });
  });

  return state;
}

test.describe('e2e_onboarding_flow', () => {
  test('new user signs up, creates org, chooses free plan, reaches the dashboard', async ({
    page,
  }) => {
    const mock = await installMock(page);
    await enablePlatform(page, mock);

    // --- 1. Sign up → verify → browser cookie-session sign-in. -------------
    await page.goto('/auth/signup');
    await page.getByLabel('Name').fill(NAME);
    await page.getByLabel('Email').fill(EMAIL);
    await page.getByLabel('Password', { exact: true }).fill(PASSWORD);
    await page.getByLabel('Confirm Password').fill(PASSWORD);
    await page.getByRole('checkbox').check();
    await page.getByRole('button', { name: 'Create Account' }).click();
    await expect(page.getByText(/check your email|Verification email sent/i)).toBeVisible();

    await page.goto(`/auth/verify-email?token=${VERIFY_TOKEN}`);
    await expect(page.getByText(/verified successfully/i)).toBeVisible();

    await page.goto('/auth/login');
    await page.getByLabel('Email').fill(EMAIL);
    await page.getByLabel('Password', { exact: true }).fill(PASSWORD);
    await page.getByRole('button', { name: 'Sign In' }).click();
    await expect.poll(() => mock.sessionIssued, { timeout: 15000 }).toBe(true);

    // The browser-readable CSRF mirror cookie that a real HTTPS sign-in leaves in
    // `document.cookie`. `route.fulfill` Set-Cookie headers are not reliably
    // committed to the page's cookie jar, and a `__Host-`/`Secure` cookie cannot
    // be observed over plain HTTP — so we seed the exact mirror cookie the
    // onboarding wizard reads back (`__Host-ah_csrf`, see `CSRF_COOKIE_NAME` in
    // js-libs/rest-client) directly via the context. `localhost` is a secure
    // context, so the `Secure`/`__Host-` constraints are satisfied. This mirrors
    // the post-sign-in browser state without weakening the wizard's real CSRF
    // read-and-echo path: the create-org double still rejects (403) any request
    // whose `X-CSRF-Token` header is missing or wrong.
    await page.context().addCookies([
      {
        name: '__Host-ah_csrf',
        value: 'csrf-onb',
        domain: 'localhost',
        path: '/',
        secure: true,
        sameSite: 'Lax',
      },
    ]);

    // --- 2. Onboarding: create org. ----------------------------------------
    await page.goto('/onboarding');
    await expect(page.getByText('Create your organization')).toBeVisible();
    await page.getByLabel('Organization Name').fill(ORG_NAME);
    // The slug auto-derives from the name; confirm it before advancing.
    await expect(page.locator('#orgSlug')).toHaveValue(ORG_SLUG);
    await page.getByRole('button', { name: 'Next' }).click();

    // --- 3. Choose the FREE plan. ------------------------------------------
    await expect(page.getByText('Choose your plan')).toBeVisible();
    await page.getByRole('button', { name: /Free/ }).click();
    await page.getByRole('button', { name: 'Next' }).click();

    // --- 4. Finish (no invites) → dashboard. -------------------------------
    await expect(page.getByText('Invite your team')).toBeVisible();
    await page.getByRole('button', { name: 'Finish' }).click();

    // The org was created with the free plan, and the wizard navigated to the
    // dashboard — the end-to-end proof that onboarding completed.
    await expect.poll(() => mock.orgCreated, { timeout: 15000 }).toBe(true);
    expect(mock.createdPlan).toBe('free');
    await expect(page).toHaveURL(/\/portal$/);
  });
});
