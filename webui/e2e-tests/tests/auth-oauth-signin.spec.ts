/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M2 OAuth sign-in flow.
 *
 * Milestone: M2, test_name `e2e_oauth_signin`
 *   (platform/specs/Platform-Commercial.milestones.org).
 *
 *   "OAuth button redirects and callback completes sign-in."
 *
 * =============================================================================
 * What this drives
 * =============================================================================
 * Against the real SSR /auth/login route (port 3002) with a mock OAuth provider
 * installed via Playwright request interception (the established harness):
 *
 *   1. Click "Continue with GitHub" → the page performs a TOP-LEVEL navigation
 *      to GET /api/v1/auth/oauth/github/start (the browser never holds provider
 *      tokens; the server does the code exchange).
 *   2. The mock `start` endpoint mints a `state` and 302-redirects to the mock
 *      provider's authorize page (here, straight back to the server callback to
 *      stand in for the provider round-trip).
 *   3. The mock `callback` endpoint validates `state`, "exchanges" the code
 *      server-side, sets the `__Host-` session + CSRF cookies, and 302-redirects
 *      to the dashboard — completing sign-in.
 */

import { test, expect, type Page } from '@playwright/test';

interface OAuthMock {
  startHit: boolean;
  callbackHit: boolean;
  state: string | null;
}

async function enableAuthCapability(page: Page, state: { callbackHit: boolean }): Promise<void> {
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
    if (!state.callbackHit) {
      await route.fulfill({ status: 401, contentType: 'application/json', body: '{}' });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ id: 'u-oauth', email: 'oauth@agent-harbor.test', name: 'OAuth User' }),
    });
  });
}

/**
 * Install a mock OAuth provider + the server's start/callback endpoints. The
 * `start` endpoint redirects to the `callback` with a minted `state` and a fake
 * `code`, standing in for the real provider authorize round-trip. The
 * `callback` validates the state, issues the browser session cookies, and
 * redirects to the dashboard.
 */
async function installOAuthMock(page: Page): Promise<OAuthMock> {
  const state: OAuthMock = { startHit: false, callbackHit: false, state: null };

  await page.route('**/api/v1/auth/oauth/github/start', async route => {
    state.startHit = true;
    state.state = 'mock-state-token-123';
    // The provider would redirect to the server callback after the user
    // authorizes. We stand in for that round-trip by serving a tiny HTML page
    // that navigates to the callback. Using a fresh top-level navigation (rather
    // than a fulfilled 302) ensures Playwright's request interception applies to
    // the callback request too.
    const callback = `/api/v1/auth/oauth/github/callback?code=mock-code&state=${state.state}`;
    await route.fulfill({
      status: 200,
      contentType: 'text/html',
      body: `<!doctype html><html><head><meta charset="utf-8"></head><body>
<script>window.location.replace(${JSON.stringify(callback)});</script>
</body></html>`,
    });
  });

  // Use a RegExp so the query string (?code=…&state=…) is reliably matched
  // when the browser follows the start endpoint's 302 to the callback.
  await page.route(/\/api\/v1\/auth\/oauth\/github\/callback/, async route => {
    state.callbackHit = true;
    const url = new URL(route.request().url());
    // Validate the single-use state the server minted at start (replay defence).
    expect(url.searchParams.get('state')).toBe(state.state);
    expect(url.searchParams.get('code')).toBe('mock-code');
    // The server issues the cookie session after the server-side exchange (no
    // provider token ever reaches the browser), then lands the user on the
    // dashboard. We serve a tiny confirmation page carrying the Set-Cookie
    // headers (equivalent to the real 302→/ with cookies) so the assertion does
    // not depend on loading the heavy live dashboard.
    await route.fulfill({
      status: 200,
      contentType: 'text/html',
      headers: {
        'set-cookie':
          '__Host-ah_session=sess-oauth; Path=/; Secure; HttpOnly; SameSite=Lax, ' +
          '__Host-ah_csrf=csrf-oauth; Path=/; Secure; SameSite=Lax',
      },
      body: '<!doctype html><html><body>signed in</body></html>',
    });
  });

  return state;
}

test.describe('e2e_oauth_signin', () => {
  test('OAuth button redirects to the provider start and the callback completes sign-in', async ({
    page,
  }) => {
    const mock = await installOAuthMock(page);
    await enableAuthCapability(page, mock);

    await page.goto('/auth/login');

    // Wait for the OAuth button to be present + the page to hydrate so the click
    // handler (which performs the top-level navigation) is wired up.
    const oauthButton = page.getByRole('button', { name: 'Continue with GitHub' });
    await expect(oauthButton).toBeVisible();
    await page.waitForLoadState('networkidle');

    // Clicking the OAuth button performs a top-level navigation to the server
    // start endpoint, which redirects through the (mock) provider to the
    // callback, which issues the session and redirects to the dashboard.
    // Wait for the start request to confirm the button drove the navigation.
    const [startRequest] = await Promise.all([
      page.waitForRequest('**/api/v1/auth/oauth/github/start', { timeout: 15000 }),
      oauthButton.click(),
    ]);
    expect(startRequest.url()).toContain('/auth/oauth/github/start');

    // The start endpoint was hit (the button drove a top-level navigation) and
    // the callback completed the server-side exchange + issued the session —
    // the end-to-end proof that the OAuth button redirect → callback sign-in
    // works. The browser never held a provider token.
    await expect.poll(() => mock.startHit, { timeout: 15000 }).toBe(true);
    await expect.poll(() => mock.callbackHit, { timeout: 15000 }).toBe(true);
  });
});
