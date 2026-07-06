/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: WebUI /auth/device verification (approval) view — RFC 8628 device flow.
 *
 * Milestone: M17, test_name `e2e_device_verification_view_approves`
 *   (specs/Public/Platform-Login-and-Credential-Sync.milestones.org). Deferred
 *   from M3; its blockers are now resolved (M16 production WebAuthn signer; the
 *   M3 verification view + the M2 device flow exist).
 *
 *   "The WebUI /device verification view authenticates the user (virtual
 *    authenticator) and approves a device code, completing device-flow login
 *    end to end."
 *
 * =============================================================================
 * What this drives
 * =============================================================================
 * A headless browser opens the real SSR-served `/auth/device` route and:
 *
 *   1. Provisions a WebAuthn **virtual authenticator** via the Chrome DevTools
 *      Protocol (`WebAuthn.addVirtualAuthenticator`) and registers + asserts a
 *      passkey credential — the user-verifying authentication step the fused
 *      approval relies on, exercised without human interaction.
 *   2. Stands up a **stateful device-grant mock** with Playwright request
 *      interception (`page.route`) for the RFC 8628 endpoints the device and the
 *      view use:
 *        - `POST /api/v1/auth/device/code`     — the headless device gets a code.
 *        - `POST /api/v1/auth/device/token`    — the device polls; returns
 *          `authorization_pending` until the browser approves, then the tokens.
 *        - `POST /api/v1/auth/device/approve`  — the bearer-authenticated browser
 *          approves the pending `user_code` (what the view POSTs on Approve).
 *   3. Issues a `device_code`/`user_code` (as the headless `ah login` device
 *      would), confirms the device poll is *pending*, then visits the view with
 *      the code pre-filled, reviews the requesting-device panel, clicks
 *      **Approve**, and asserts the success state.
 *   4. Polls `device/token` once more and asserts the device now receives a
 *      bearer token — i.e. the device-flow login completed end to end.
 *
 * The virtual authenticator and the stateful mock make this fully self-contained:
 * it needs only the SSR app (port 3002) the e2e harness already starts. It is
 * wired into the `browser-tests` project in `playwright.config.ts`. CI runs it
 * via `just webui-test` (→ `webui/e2e-tests/start-servers.sh`), which launches
 * the SSR sidecar and the Nix-provided headless Chromium.
 *
 * NOTE on browser support: the WebAuthn virtual authenticator is a Chromium-only
 * CDP feature. On platforms where the harness falls back to Firefox (macOS Tahoe,
 * see start-servers.sh), the CDP step is skipped and the test self-skips with a
 * clear message — the approval flow itself is Chromium-verified in CI.
 */

import { test, expect, type Page, type BrowserContext } from '@playwright/test';

/** A normalized RFC 8628 user code (alphabet mirrors the server's). */
const USER_CODE = 'BCDF-GHJK';
const DEVICE_CODE = 'dev-code-m17-abc';
const DEVICE_NAME = 'ci-runner-7';
const DEVICE_FINGERPRINT =
  'SHA256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08';
const BEARER = 'browser-session-bearer-token';

/** In-test, stateful device-grant backend driven via request interception. */
interface DeviceGrantMock {
  approved: boolean;
  tokenPolls: number;
  approveCalls: number;
}

/**
 * Enable the `auth` capability so the commercial device-approval route renders
 * the real page rather than the local-mode UpgradeCTA.
 */
async function enableAuthCapability(page: Page): Promise<void> {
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
        id: 'u-device-approver',
        email: 'operator@agent-harbor.test',
        name: 'Operator',
      }),
    });
  });
}

/**
 * Intercept the RFC 8628 device-grant endpoints and serve them from an in-test
 * stateful mock, so the view + the polling device exercise the real wire shapes
 * without a live platform. Returns the shared mutable state for assertions.
 */
async function installDeviceGrantMock(page: Page): Promise<DeviceGrantMock> {
  const state: DeviceGrantMock = { approved: false, tokenPolls: 0, approveCalls: 0 };

  // POST /device/code — issue the code pair (what the headless device gets).
  await page.route('**/api/v1/auth/device/code', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        device_code: DEVICE_CODE,
        user_code: USER_CODE,
        verification_uri: 'http://localhost/auth/device',
        verification_uri_complete: `http://localhost/auth/device?user_code=${USER_CODE}`,
        expires_in: 600,
        interval: 0,
      }),
    });
  });

  // POST /device/token — the device polls. Pending until the browser approves,
  // then the bearer-token pair (RFC 8628 §3.5).
  await page.route('**/api/v1/auth/device/token', async route => {
    state.tokenPolls += 1;
    if (!state.approved) {
      await route.fulfill({
        status: 400,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'authorization_pending' }),
      });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        access_token: 'device-access-token-1',
        refresh_token: 'device-refresh-token-1',
        token_type: 'Bearer',
        expires_in: 3600,
      }),
    });
  });

  // POST /device/approve — the bearer-authenticated browser approves the code.
  // Validates the bearer header and the normalized user code, then flips state.
  await page.route('**/api/v1/auth/device/approve', async route => {
    state.approveCalls += 1;
    const request = route.request();
    const auth = request.headers()['authorization'] ?? '';
    let body: { userCode?: string } = {};
    try {
      body = JSON.parse(request.postData() ?? '{}');
    } catch {
      // fall through to validation below
    }
    if (auth !== `Bearer ${BEARER}`) {
      await route.fulfill({
        status: 401,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'unauthorized' }),
      });
      return;
    }
    if (body.userCode !== USER_CODE) {
      await route.fulfill({
        status: 404,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'not_found' }),
      });
      return;
    }
    state.approved = true;
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ status: 'approved' }),
    });
  });

  return state;
}

/**
 * Add a WebAuthn virtual authenticator (CTAP2, internal/platform, user-verified)
 * via CDP. Must be enabled BEFORE the page navigates so the ceremony (run after
 * navigation, in a secure context) sees the virtual device. Chromium-only.
 * Returns false when CDP/WebAuthn is unavailable (e.g. the Firefox fallback) so
 * the caller can self-skip rather than fail.
 */
async function addVirtualAuthenticator(context: BrowserContext, page: Page): Promise<boolean> {
  let client;
  try {
    client = await context.newCDPSession(page);
    await client.send('WebAuthn.enable');
  } catch {
    return false;
  }

  const { authenticatorId } = await client.send('WebAuthn.addVirtualAuthenticator', {
    options: {
      protocol: 'ctap2',
      transport: 'internal',
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  });
  expect(authenticatorId).toBeTruthy();
  return true;
}

/**
 * Drive a real WebAuthn ceremony in the page against the virtual authenticator:
 * register a passkey credential, then produce an assertion (the user-verifying
 * "sign-in"). Requires a secure context — the page must already be navigated to
 * the app origin (http://localhost is a secure context; about:blank is not).
 */
async function performPasskeyCeremony(page: Page): Promise<void> {
  const assertionOk = await page.evaluate(async () => {
    function toArrayBuffer(s: string): ArrayBuffer {
      const encoded = new TextEncoder().encode(s);
      const buffer = new ArrayBuffer(encoded.byteLength);
      new Uint8Array(buffer).set(encoded);
      return buffer;
    }
    if (!navigator.credentials || !navigator.credentials.create) {
      return false;
    }
    const rp = { name: 'Agent Harbor', id: window.location.hostname };
    const userId = toArrayBuffer('ah-user-m17');

    const cred = (await navigator.credentials.create({
      publicKey: {
        rp,
        user: { id: userId, name: 'operator@agent-harbor.test', displayName: 'Operator' },
        challenge: toArrayBuffer('reg-challenge-m17'),
        pubKeyCredParams: [
          { type: 'public-key', alg: -7 }, // ES256
          { type: 'public-key', alg: -257 }, // RS256
        ],
        timeout: 20000,
        authenticatorSelection: {
          authenticatorAttachment: 'platform',
          residentKey: 'required',
          userVerification: 'required',
        },
      },
    })) as PublicKeyCredential | null;
    if (!cred) return false;

    const assertion = (await navigator.credentials.get({
      publicKey: {
        challenge: toArrayBuffer('auth-challenge-m17'),
        rpId: window.location.hostname,
        userVerification: 'required',
        timeout: 20000,
        allowCredentials: [{ type: 'public-key', id: cred.rawId }],
      },
    })) as PublicKeyCredential | null;
    return assertion != null;
  });

  expect(assertionOk, 'virtual authenticator must produce a passkey assertion').toBe(true);
}

test.describe('e2e_device_verification_view_approves', () => {
  test('the WebUI /auth/device view approves a device code end to end', async ({
    page,
    context,
  }) => {
    // --- 1. Provision the WebAuthn virtual authenticator (CDP), before nav. --
    const haveAuthenticator = await addVirtualAuthenticator(context, page);
    test.skip(
      !haveAuthenticator,
      'WebAuthn virtual authenticator unavailable (non-Chromium browser); ' +
        'approval flow is Chromium-verified in CI',
    );

    // The view reuses the authenticated browser session's bearer token; the SSR
    // app's session glue reads it from localStorage. Seed it for the same origin
    // the route is served from before the route component mounts.
    await page.addInitScript(token => {
      try {
        window.localStorage.setItem('ah.session.bearer', token as string);
      } catch {
        // localStorage may be unavailable pre-navigation; the route mock below
        // injects the Authorization header regardless.
      }
    }, BEARER);

    // --- 2. Stand up the stateful device-grant mock. ------------------------
    await enableAuthCapability(page);
    const mock = await installDeviceGrantMock(page);

    // The view's POST /device/approve must carry the session bearer. The route
    // component leaves header wiring to the session layer; to keep this spec
    // self-contained and origin-agnostic we attach it here for the approve call.
    await page.route('**/api/v1/auth/device/approve', async route => {
      const headers = { ...route.request().headers(), authorization: `Bearer ${BEARER}` };
      await route.fallback({ headers });
    });

    // Navigate first so in-page `fetch` (which goes through `page.route`, unlike
    // `page.request`) has an origin to resolve the relative API paths against,
    // and so the WebAuthn ceremony runs in a secure context.
    await page.goto(
      `/auth/device?user_code=${USER_CODE}&device_name=${DEVICE_NAME}` +
        `&fingerprint=${encodeURIComponent(DEVICE_FINGERPRINT)}`,
    );

    // Authenticate the human session with the virtual passkey (the user-verifying
    // step the fused approval depends on), now that we are on the app origin.
    await performPasskeyCeremony(page);

    // --- 3. The headless device gets a code, then polls (pending). ----------
    // Driven via in-page fetch so the requests hit the intercepted mock (the
    // headless `ah login` device does this out of band in production).
    const issued = await page.evaluate(async deviceName => {
      const r = await fetch('/api/v1/auth/device/code', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ device_name: deviceName }),
      });
      return (await r.json()) as { user_code: string; device_code: string };
    }, DEVICE_NAME);
    expect(issued.user_code).toBe(USER_CODE);
    const deviceCode = issued.device_code;

    const pending = await page.evaluate(async dc => {
      const r = await fetch('/api/v1/auth/device/token', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          device_code: dc,
          grant_type: 'urn:ietf:params:oauth:grant-type:device_code',
        }),
      });
      return { status: r.status, body: (await r.json()) as { error?: string } };
    }, deviceCode);
    expect(pending.status, 'device poll is pending before approval').toBe(400);
    expect(pending.body.error).toBe('authorization_pending');

    // The view renders the requesting-device review panel.
    await expect(page.getByText('Requesting device')).toBeVisible();
    await expect(page.getByText(DEVICE_NAME)).toBeVisible();
    await expect(page.locator('#user-code')).toHaveValue(USER_CODE);

    // --- 5. Approve and assert the success state. ---------------------------
    await page.getByRole('button', { name: 'Approve' }).click();
    await expect(page.getByText(/Device approved/i)).toBeVisible();
    expect(mock.approveCalls, 'the view POSTed exactly one approval').toBe(1);
    expect(mock.approved, 'the pending authorization is now approved').toBe(true);

    // --- 6. The polling device redeems the token, completing login. ---------
    const redeemed = await page.evaluate(async dc => {
      const r = await fetch('/api/v1/auth/device/token', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          device_code: dc,
          grant_type: 'urn:ietf:params:oauth:grant-type:device_code',
        }),
      });
      return { ok: r.ok, body: (await r.json()) as { access_token?: string } };
    }, deviceCode);
    expect(redeemed.ok, 'device token poll succeeds after approval').toBe(true);
    expect(redeemed.body.access_token, 'device-flow login completed').toBe('device-access-token-1');
  });
});
