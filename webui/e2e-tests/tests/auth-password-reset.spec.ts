/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M2 password-reset flow.
 *
 * Milestone: M2, test_name `e2e_password_reset_flow`
 *   (platform/specs/Platform-Commercial.milestones.org).
 *
 *   "Request reset, use token, sign in with new password."
 *
 * =============================================================================
 * What this drives
 * =============================================================================
 * Against the real SSR auth routes (port 3002) with a stateful in-test backend
 * (Playwright `page.route`, mirroring `device-verification.spec.ts`):
 *
 *   1. Request a reset link at /auth/reset-password (POST
 *      /api/v1/auth/reset-password) → non-committal confirmation copy.
 *   2. Open the reset link /auth/reset-password?token=… and set a new password
 *      (POST /api/v1/auth/reset-password/confirm) → success panel.
 *   3. Sign in with the NEW password at /auth/login using the browser
 *      cookie-session model → reach the dashboard.
 */

import { test, expect, type Page } from '@playwright/test';

const EMAIL = 'reset-me@agent-harbor.test';
const OLD_PASSWORD = 'OldPass!123';
const NEW_PASSWORD = 'BrandNew!456';
const RESET_TOKEN = 'reset-token-m2-xyz';

interface ResetMock {
  requested: boolean;
  password: string;
  signedIn: boolean;
}

async function enableAuthCapability(page: Page, state: { signedIn: boolean }): Promise<void> {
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
    if (!state.signedIn) {
      await route.fulfill({ status: 401, contentType: 'application/json', body: '{}' });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ id: 'u-reset', email: EMAIL, name: 'Reset User' }),
    });
  });
}

async function installResetMock(page: Page): Promise<ResetMock> {
  const state: ResetMock = { requested: false, password: OLD_PASSWORD, signedIn: false };

  // Register the LESS specific request endpoint FIRST. Playwright evaluates
  // routes in REVERSE registration order (LIFO), so the more specific
  // `/confirm` route registered next wins for confirm URLs, while plain
  // `/reset-password` (request) still matches request URLs.
  await page.route('**/api/v1/auth/reset-password', async route => {
    state.requested = true;
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        message: 'If an account exists with that email, a reset link has been sent.',
      }),
    });
  });

  await page.route('**/api/v1/auth/reset-password/confirm', async route => {
    const body = JSON.parse(route.request().postData() ?? '{}');
    if (body.token !== RESET_TOKEN) {
      await route.fulfill({
        status: 400,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'bad_request', message: 'Invalid or expired token' }),
      });
      return;
    }
    state.password = body.newPassword;
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ message: 'Password has been reset successfully.' }),
    });
  });

  await page.route('**/api/v1/auth/signin', async route => {
    const body = JSON.parse(route.request().postData() ?? '{}');
    expect(body.clientType).toBe('browser');
    if (body.email !== EMAIL || body.password !== state.password) {
      await route.fulfill({
        status: 401,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'unauthorized', message: 'Invalid credentials' }),
      });
      return;
    }
    state.signedIn = true;
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      headers: {
        'set-cookie':
          '__Host-ah_session=sess-reset; Path=/; Secure; HttpOnly; SameSite=Lax, ' +
          '__Host-ah_csrf=csrf-reset; Path=/; Secure; SameSite=Lax',
      },
      body: JSON.stringify({ user: { id: 'u-reset', email: EMAIL, name: 'Reset User' } }),
    });
  });

  return state;
}

test.describe('e2e_password_reset_flow', () => {
  test('requests a reset, sets a new password via token, then signs in with it', async ({
    page,
  }) => {
    const mock = await installResetMock(page);
    await enableAuthCapability(page, mock);

    // --- 1. Request the reset link. ----------------------------------------
    await page.goto('/auth/reset-password');
    await page.getByLabel('Email').fill(EMAIL);
    await page.getByRole('button', { name: 'Send Reset Link' }).click();
    await expect(page.getByText(/reset link has been sent/i)).toBeVisible();
    expect(mock.requested).toBe(true);

    // --- 2. Open the link and set a new password. --------------------------
    await page.goto(`/auth/reset-password?token=${RESET_TOKEN}`);
    await page.getByLabel('New Password').fill(NEW_PASSWORD);
    await page.getByLabel('Confirm Password').fill(NEW_PASSWORD);
    await page.getByRole('button', { name: 'Reset Password' }).click();
    await expect(page.getByText(/reset successfully/i)).toBeVisible();
    expect(mock.password).toBe(NEW_PASSWORD);

    // --- 3. Sign in with the NEW password. ---------------------------------
    await page.goto('/auth/login');
    await page.getByLabel('Email').fill(EMAIL);
    await page.getByLabel('Password', { exact: true }).fill(NEW_PASSWORD);
    await page.getByRole('button', { name: 'Sign In' }).click();

    // The cookie session is issued with the NEW password — this is the
    // end-to-end proof of "sign in with the new password" (the server accepted
    // the new credential and minted the __Host- session). A wrong password
    // would have produced a 401 and left `signedIn` false.
    await expect.poll(() => mock.signedIn, { timeout: 15000 }).toBe(true);

    // The client handled success: no error banner is shown on the form.
    await expect(page.getByText('Invalid credentials')).toHaveCount(0);
  });
});
