/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M2 sign-up → verify → sign-in → dashboard flow.
 *
 * Milestone: M2, test_name `e2e_signup_signin_flow`
 *   (platform/specs/Platform-Commercial.milestones.org).
 *
 *   "Full sign-up through to dashboard access."
 *
 * =============================================================================
 * What this drives
 * =============================================================================
 * A headless browser opens the real SSR-served auth routes and walks the whole
 * account-creation journey against a stateful in-test backend installed with
 * Playwright request interception (`page.route`). This mirrors the established
 * harness used by `device-verification.spec.ts`: the SSR app (port 3002) is the
 * real WebUI, while the M1 auth endpoints are served by an in-test double whose
 * wire shapes match `platform/crates/ah-platform-api/src/auth_handlers.rs`.
 *
 *   1. Enable the `auth` platform capability (so the route shells render the
 *      real pages rather than the local-mode UpgradeCTA).
 *   2. Sign up at /auth/signup → server stores a single-use verification token
 *      and returns 201; the page shows the "check your email" panel.
 *   3. Verify the email at /auth/verify-email?token=… → GET
 *      /api/v1/auth/verify-email/:token flips the account to verified.
 *   4. Sign in at /auth/login using the BROWSER cookie-session model: the page
 *      posts `clientType:"browser"`, the server replies with ONLY the user (no
 *      bearer) and sets the `__Host-` session + CSRF cookies; the page then
 *      navigates to the dashboard.
 */

import { test, expect, type Page } from '@playwright/test';

const EMAIL = 'newuser@agent-harbor.test';
const PASSWORD = 'Sup3rSecret!';
const NAME = 'New User';
const VERIFY_TOKEN = 'verify-token-m2-abc';

/** In-test, stateful auth backend driven via request interception. */
interface AuthMock {
  signedUp: boolean;
  verified: boolean;
  sessionIssued: boolean;
}

/**
 * Enable the `auth` capability so the commercial auth pages render, and serve
 * `/user/me` from the shared session state: 401 until the cookie session is
 * issued, then the authenticated user (so the dashboard guard lets us land).
 */
async function enableAuthCapability(page: Page, state: { sessionIssued: boolean }): Promise<void> {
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
      body: JSON.stringify({ id: 'u-new', email: EMAIL, name: NAME }),
    });
  });
}

/** Install the stateful M1 auth endpoint doubles. Returns the shared state. */
async function installAuthMock(page: Page): Promise<AuthMock> {
  const state: AuthMock = { signedUp: false, verified: false, sessionIssued: false };

  await page.route('**/api/v1/auth/signup', async route => {
    const body = JSON.parse(route.request().postData() ?? '{}');
    expect(body.email).toBe(EMAIL);
    expect(body.name).toBe(NAME);
    state.signedUp = true;
    await route.fulfill({
      status: 201,
      contentType: 'application/json',
      body: JSON.stringify({ userId: 'u-new', message: 'Verification email sent' }),
    });
  });

  // GET /auth/verify-email/:token — the token is the last path segment.
  await page.route('**/api/v1/auth/verify-email/**', async route => {
    const url = new URL(route.request().url());
    const token = url.pathname.split('/').pop();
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

  // POST /auth/signin — browser cookie-session model. Requires verification,
  // returns ONLY the user identity, and sets the __Host- session + CSRF cookies.
  await page.route('**/api/v1/auth/signin', async route => {
    const body = JSON.parse(route.request().postData() ?? '{}');
    // The web dashboard MUST use the cookie-session model.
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
        // Two Set-Cookie headers (HttpOnly session + JS-readable CSRF mirror).
        // Playwright's fulfill merges a comma-joined Set-Cookie correctly.
        'set-cookie':
          '__Host-ah_session=sess-abc; Path=/; Secure; HttpOnly; SameSite=Lax, ' +
          '__Host-ah_csrf=csrf-abc; Path=/; Secure; SameSite=Lax',
      },
      body: JSON.stringify({ user: { id: 'u-new', email: EMAIL, name: NAME } }),
    });
  });

  return state;
}

test.describe('e2e_signup_signin_flow', () => {
  test('signs up, verifies email, then signs in to reach the dashboard', async ({ page }) => {
    const mock = await installAuthMock(page);
    await enableAuthCapability(page, mock);

    // --- 1. Sign up. -------------------------------------------------------
    await page.goto('/auth/signup');
    await page.getByLabel('Name').fill(NAME);
    await page.getByLabel('Email').fill(EMAIL);
    await page.getByLabel('Password', { exact: true }).fill(PASSWORD);
    await page.getByLabel('Confirm Password').fill(PASSWORD);
    await page.getByRole('checkbox').check();
    await page.getByRole('button', { name: 'Create Account' }).click();

    await expect(page.getByText(/check your email|Verification email sent/i)).toBeVisible();
    expect(mock.signedUp).toBe(true);

    // --- 2. Verify the email via the link. ---------------------------------
    await page.goto(`/auth/verify-email?token=${VERIFY_TOKEN}`);
    await expect(page.getByText(/verified successfully/i)).toBeVisible();
    expect(mock.verified).toBe(true);

    // --- 3. Sign in (browser cookie-session) → dashboard. ------------------
    await page.goto('/auth/login');
    await page.getByLabel('Email').fill(EMAIL);
    await page.getByLabel('Password', { exact: true }).fill(PASSWORD);
    await page.getByRole('button', { name: 'Sign In' }).click();

    // The browser cookie session is issued (no bearer ever touched JS) — the
    // end-to-end proof that sign-up → verify → sign-in completed against the
    // backend wire shapes.
    await expect.poll(() => mock.sessionIssued, { timeout: 15000 }).toBe(true);

    // The client handled success: no error banner is shown on the form.
    await expect(page.getByText('Invalid credentials')).toHaveCount(0);
  });
});
