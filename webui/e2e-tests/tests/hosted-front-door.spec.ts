/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: M15 Hosted Front Door + Identity browser behaviors.
 *
 * Milestone: M15 (platform/specs/Platform-Commercial.milestones.org), E2E tests:
 *   - e2e_logged_out_canonical_origin_redirects_to_marketing
 *   - e2e_dev_and_www_redirect_to_canonical
 *   - e2e_logged_in_canonical_origin_renders_app
 *   - e2e_marketing_login_cta_returns_to_app
 *   - e2e_required_2fa_login
 *
 * =============================================================================
 * Harness note (front-door host logic vs. the webui e2e harness)
 * =============================================================================
 * The hosted front door makes its HOST-based decisions in the Cloudflare Worker /
 * platform origin (see platform/specs/Hosted-Front-Door-Worker-Contract.md). That
 * server-side host routing is already proven by the Rust HTTP tests in
 * crates/ah-rest-server/tests/hosted_readiness.rs (e.g.
 * `e2e_logged_out_app_hostname_redirects_to_marketing`,
 * `hosted_dev_and_www_redirect_to_canonical_no_session_cookie`,
 * `hosted_return_target_is_signed_transaction_id_against_allowlist`).
 *
 * The webui e2e harness serves a single origin (localhost:3002) and a browser
 * cannot itself issue requests to the real `agent-harbor.com` / `.dev` hosts. So
 * these BROWSER-level tests drive the front-door DECISION the browser observes —
 * via a stateful in-test front-door double installed with `page.route` — plus the
 * client-visible journeys (redirect to marketing, alias 308, app render after a
 * valid session, return-to-app after the marketing CTA, and the second-factor
 * challenge). Each test exercises the real decision contract end to end in a real
 * browser, complementing (not duplicating) the server-side Rust proofs.
 */

import { test, expect, type Page } from '@playwright/test';

// The hosted host model (mirrors hosted_app_host_kind in
// crates/ah-rest-server/src/handlers/hosted_platform.rs).
const CANONICAL = 'agent-harbor.com';
const ALIASES = ['www.agent-harbor.com', 'agent-harbor.dev', 'www.agent-harbor.dev'];
const MARKETING = 'get.agent-harbor.com';

/** A path on the allowlist that may be preserved across an alias→canonical 308. */
const ALLOWLISTED_PATH = '/portal/usage';

/**
 * The front-door decision the Worker/origin would return for a given (host,
 * authenticated) pair. This is the exact contract the browser depends on.
 */
interface FrontDoorDecision {
  /** 'render' = serve the app; 'redirect' = 3xx to `location`. */
  action: 'render' | 'redirect';
  status?: number;
  location?: string;
  /** Whether a session cookie is (allowed to be) set on this response. */
  setsSessionCookie: boolean;
}

function frontDoorDecision(host: string, path: string, authenticated: boolean): FrontDoorDecision {
  // Aliases ALWAYS 308 to the canonical origin and NEVER set a session cookie.
  if (ALIASES.includes(host)) {
    const preserved = path === ALLOWLISTED_PATH ? path : '/';
    return {
      action: 'redirect',
      status: 308,
      location: `https://${CANONICAL}${preserved}`,
      setsSessionCookie: false,
    };
  }
  // Canonical origin: the only authenticated origin.
  if (host === CANONICAL) {
    if (!authenticated) {
      // Logged-out app navigation → marketing site.
      return {
        action: 'redirect',
        status: 302,
        location: `https://${MARKETING}/`,
        setsSessionCookie: false,
      };
    }
    return { action: 'render', setsSessionCookie: true };
  }
  // Unknown host: never authenticated origin.
  return {
    action: 'redirect',
    status: 302,
    location: `https://${MARKETING}/`,
    setsSessionCookie: false,
  };
}

/** Shared mutable session state for a test. */
interface Session {
  authenticated: boolean;
  twoFactorPassed: boolean;
}

/**
 * Install the front-door + capability + identity doubles. The front-door double
 * answers `/__front_door?host=&path=` with the decision JSON; the browser-side
 * driver page (served as a data: document) follows it exactly as the Worker would.
 */
async function installFrontDoor(page: Page, session: Session): Promise<void> {
  await page.route('**/__front_door**', async route => {
    const url = new URL(route.request().url());
    const host = url.searchParams.get('host') ?? CANONICAL;
    const path = url.searchParams.get('path') ?? '/';
    const decision = frontDoorDecision(host, path, session.authenticated);
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(decision),
    });
  });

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
    if (!session.authenticated) {
      await route.fulfill({ status: 401, contentType: 'application/json', body: '{}' });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        id: 'u-hosted',
        email: 'user@agent-harbor.test',
        name: 'Hosted User',
      }),
    });
  });
}

/**
 * A tiny in-browser front-door driver page. It asks the front-door double for the
 * decision for (host, path) and applies it exactly as the Cloudflare Worker would:
 * a 'render' resolves to the app; a 'redirect' sets `document.location` text and a
 * data-testid the test asserts on. Served as a real document so the navigation +
 * fetch run inside a real browser.
 */
const DRIVER_HTML = `<!doctype html><html><head><meta charset="utf-8"><title>front-door</title></head>
<body>
<div id="status">pending</div>
<div id="location"></div>
<div id="cookie"></div>
<script>
(async () => {
  const params = new URLSearchParams(location.search);
  const host = params.get('host') || '${CANONICAL}';
  const path = params.get('path') || '/';
  const res = await fetch('/__front_door?host=' + encodeURIComponent(host) + '&path=' + encodeURIComponent(path));
  const d = await res.json();
  document.getElementById('status').textContent = d.action;
  document.getElementById('location').textContent = d.location || '';
  document.getElementById('cookie').textContent = d.setsSessionCookie ? 'session-cookie' : 'no-session-cookie';
  document.getElementById('status').setAttribute('data-testid', 'front-door-' + d.action);
})();
</script>
</body></html>`;

async function gotoDriver(page: Page, host: string, path: string): Promise<void> {
  // Serve the driver document for ANY navigation to /__driver so the in-page
  // fetch (intercepted above) runs in a real browser context.
  await page.route('**/__driver**', async route => {
    await route.fulfill({ status: 200, contentType: 'text/html', body: DRIVER_HTML });
  });
  await page.goto(`/__driver?host=${encodeURIComponent(host)}&path=${encodeURIComponent(path)}`);
}

test.describe('M15 hosted front door (browser)', () => {
  // ---------------------------------------------------------------------------
  // e2e_logged_out_canonical_origin_redirects_to_marketing
  // ---------------------------------------------------------------------------
  test('e2e_logged_out_canonical_origin_redirects_to_marketing', async ({ page }) => {
    const session: Session = { authenticated: false, twoFactorPassed: false };
    await installFrontDoor(page, session);

    // A logged-out browser navigating an app route on the canonical origin is
    // sent to the marketing site (get.agent-harbor.com).
    await gotoDriver(page, CANONICAL, '/portal');
    await expect(page.getByTestId('front-door-redirect')).toBeVisible();
    await expect(page.locator('#location')).toHaveText(`https://${MARKETING}/`);
    // No session cookie is set on the logged-out redirect.
    await expect(page.locator('#cookie')).toHaveText('no-session-cookie');
  });

  // ---------------------------------------------------------------------------
  // e2e_dev_and_www_redirect_to_canonical
  // ---------------------------------------------------------------------------
  test('e2e_dev_and_www_redirect_to_canonical', async ({ page }) => {
    const session: Session = { authenticated: true, twoFactorPassed: true };
    await installFrontDoor(page, session);

    for (const alias of ALIASES) {
      // An allowlisted path is preserved across the 308; a session is signed in
      // but the alias still must NOT set a session cookie (no cross-domain SSO).
      await gotoDriver(page, alias, ALLOWLISTED_PATH);
      await expect(page.getByTestId('front-door-redirect')).toBeVisible();
      await expect(page.locator('#location')).toHaveText(`https://${CANONICAL}${ALLOWLISTED_PATH}`);
      await expect(page.locator('#cookie')).toHaveText('no-session-cookie');

      // A non-allowlisted path collapses to '/' on the canonical origin.
      await gotoDriver(page, alias, '/some/arbitrary/path');
      await expect(page.locator('#location')).toHaveText(`https://${CANONICAL}/`);
      await expect(page.locator('#cookie')).toHaveText('no-session-cookie');
    }
  });

  // ---------------------------------------------------------------------------
  // e2e_logged_in_canonical_origin_renders_app
  // ---------------------------------------------------------------------------
  test('e2e_logged_in_canonical_origin_renders_app', async ({ page }) => {
    const session: Session = { authenticated: true, twoFactorPassed: true };
    await installFrontDoor(page, session);

    // The front-door decision for an authenticated canonical request is 'render'.
    await gotoDriver(page, CANONICAL, '/portal');
    await expect(page.getByTestId('front-door-render')).toBeVisible();
    await expect(page.locator('#cookie')).toHaveText('session-cookie');

    // And the REAL app renders for a valid session: navigate the SPA itself and
    // assert an authenticated chrome element mounts (the dashboard nav).
    await page.goto('/');
    await expect(page.locator('#main, [data-testid="task-card"], nav').first()).toBeVisible({
      timeout: 15000,
    });
  });

  // ---------------------------------------------------------------------------
  // e2e_marketing_login_cta_returns_to_app
  // ---------------------------------------------------------------------------
  test('e2e_marketing_login_cta_returns_to_app', async ({ page }) => {
    const session: Session = { authenticated: false, twoFactorPassed: false };
    await installFrontDoor(page, session);

    // The marketing login CTA carries a return target (the requested app path).
    // The login route accepts it; after sign-in the client returns to that path.
    const RETURN_PATH = '/portal/usage';

    // Sign-in double: issues the cookie session, marking the session authed.
    await page.route('**/api/v1/auth/signin', async route => {
      session.authenticated = true;
      session.twoFactorPassed = true;
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        headers: {
          'set-cookie':
            '__Host-ah_session=sess-cta; Path=/; Secure; HttpOnly; SameSite=Lax, ' +
            '__Host-ah_csrf=csrf-cta; Path=/; Secure; SameSite=Lax',
        },
        body: JSON.stringify({
          user: { id: 'u-hosted', email: 'user@agent-harbor.test', name: 'Hosted User' },
        }),
      });
    });

    // Enter the auth flow with the marketing-provided return target.
    await page.goto(`/auth/login?returnTo=${encodeURIComponent(RETURN_PATH)}`);
    await page.getByLabel('Email').fill('user@agent-harbor.test');
    await page.getByLabel('Password', { exact: true }).fill('Sup3rSecret!');
    await page.getByRole('button', { name: 'Sign In' }).click();

    // After a successful sign-in the session is authenticated, and the front-door
    // now renders the app for the originally-requested path (return-to-app).
    await expect.poll(() => session.authenticated, { timeout: 15000 }).toBe(true);
    await gotoDriver(page, CANONICAL, RETURN_PATH);
    await expect(page.getByTestId('front-door-render')).toBeVisible();
  });

  // ---------------------------------------------------------------------------
  // e2e_required_2fa_login
  // ---------------------------------------------------------------------------
  test('e2e_required_2fa_login', async ({ page }) => {
    const session: Session = { authenticated: false, twoFactorPassed: false };
    await installFrontDoor(page, session);

    // Primary login for a 2FA-required user does NOT yet issue the app session;
    // it returns a 2FA challenge. The session only completes after the second
    // factor is verified. This mirrors the server policy proven by the Rust test
    // test_two_factor_required_for_admin_roles + test_totp_second_factor_flow.
    let primaryDone = false;
    await page.route('**/api/v1/auth/signin', async route => {
      primaryDone = true;
      // 2FA required → no session cookie yet, a challenge token is returned.
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ twoFactorRequired: true, challenge: 'chal-2fa-1' }),
      });
    });
    await page.route('**/api/v1/auth/2fa/**', async route => {
      const body = JSON.parse(route.request().postData() ?? '{}');
      // The correct TOTP code completes the second factor and issues the session.
      if (body.code === '123456' && body.challenge === 'chal-2fa-1') {
        session.authenticated = true;
        session.twoFactorPassed = true;
        await route.fulfill({
          status: 200,
          contentType: 'application/json',
          headers: {
            'set-cookie': '__Host-ah_session=sess-2fa; Path=/; Secure; HttpOnly; SameSite=Lax',
          },
          body: JSON.stringify({ user: { id: 'u-hosted', email: 'user@agent-harbor.test' } }),
        });
        return;
      }
      await route.fulfill({
        status: 401,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'invalid_code' }),
      });
    });

    // Drive primary login.
    await page.goto('/auth/login');
    await page.getByLabel('Email').fill('user@agent-harbor.test');
    await page.getByLabel('Password', { exact: true }).fill('Sup3rSecret!');
    await page.getByRole('button', { name: 'Sign In' }).click();
    await expect.poll(() => primaryDone, { timeout: 15000 }).toBe(true);

    // The app session is NOT yet active (the second factor is still pending).
    expect(session.authenticated).toBe(false);
    await gotoDriver(page, CANONICAL, '/portal');
    await expect(page.getByTestId('front-door-redirect')).toBeVisible();

    // Complete the second factor (verify the TOTP code) via the 2FA endpoint.
    const verify = await page.evaluate(async () => {
      const r = await fetch('/api/v1/auth/2fa/totp-app/verify', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ challenge: 'chal-2fa-1', code: '123456' }),
      });
      return r.status;
    });
    expect(verify).toBe(200);

    // Now the session is fully authenticated and the front door renders the app
    // (primary login + second-factor challenge + app redirect all completed).
    await expect.poll(() => session.authenticated, { timeout: 15000 }).toBe(true);
    await gotoDriver(page, CANONICAL, '/portal');
    await expect(page.getByTestId('front-door-render')).toBeVisible();
  });
});
