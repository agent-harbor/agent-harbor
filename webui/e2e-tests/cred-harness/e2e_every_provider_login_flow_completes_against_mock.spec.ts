/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * M2 verification — `e2e_every_provider_login_flow_completes_against_mock`.
 *
 * The multi-provider browser-login gate: one leg per provider, each driving REAL
 * Chromium (Playwright) through the provider's sign-in against the hermetic
 * vendor fixtures of `ah-cred-test-server` (`/vendor/<provider>/...`, invented
 * content, generic markup carrying only the `data-testid` locator contract) and
 * capturing the reusable credential the Rust adapters
 * (`ah_credentials::provider_login`, `login_driver`) capture over HTTP:
 *
 *  - claude  — password login, minted setup-token (M0 `password` class);
 *  - codex   — OpenAI OAuth: identifier step, password step, consent, redirect to
 *              the CLI's loopback listener, PKCE code exchange;
 *  - grok    — OpenID Connect discovery, one-step credentials, consent, exchange;
 *  - gemini  — Google is escalation-first: the browser stops at the sign-in
 *              (the operator's step; here the test plays the operator in the same
 *              browser context), then the CLI OAuth login and the device-bound
 *              session cookie are captured with no further password;
 *  - copilot — GitHub credentials, "sudo" password re-entry, fine-grained token
 *              form with only Copilot Requests, token shown once;
 *  - cursor  — dashboard API key, and the CLI native-login approval + poll.
 *
 * The redirect target is the fixture-hosted callback page (a loopback redirect
 * URI, as RFC 8252 allows), standing in for the CLI's own listener. Second-factor challenges are covered by
 * the Rust tests (`provider_logins_m2.rs`) through the real challenge hook; this
 * browser spec never invents a factor and fails if one is asked.
 */

import { test, expect } from '@playwright/test';
import { CredMockServer } from './support/mock-server';
import {
  authorizeUrl,
  codeFromRedirect,
  driveSignIn,
  exchangeCode,
  newPkce,
  reachedRedirect,
  callbackUri,
  FIXTURE_EMAIL,
} from './support/vendor-login';
import { createHash, randomBytes } from 'node:crypto';

let server: CredMockServer;

test.beforeAll(async () => {
  server = await CredMockServer.start();
});

test.afterAll(async () => {
  await server?.stop();
});

test.describe.configure({ mode: 'serial' });

test.describe('e2e_every_provider_login_flow_completes_against_mock', () => {
  test.beforeEach(async () => {
    await server.setConfig({});
    await server.reset();
    await server.resetVendor();
    await server.setVendorConfig({});
  });

  // --- Claude: setup-token interactive login via Chromium. ---
  test('claude setup-token login completes navigate -> login -> capture', async ({ page }) => {
    await page.goto(server.loginUrl('password'));
    await expect(page.getByTestId('login-title')).toBeVisible();

    // The durable identity session's interactive login.
    await page.getByTestId('username').fill('subscriber@example.com');
    await page.getByTestId('password').fill('correct horse battery staple');
    await page.getByTestId('submit').click();

    // Capture the minted setup-token (production: CLAUDE_CODE_OAUTH_TOKEN).
    await expect(page.getByTestId('login-success')).toBeVisible();
    const setupToken = await page.getByTestId('minted-token').innerText();
    expect(setupToken).toContain('mock-password-token-');
    expect(setupToken.length).toBeGreaterThan(0);
  });

  // --- Codex / ChatGPT: OAuth authorization code + PKCE, two-step sign-in. ---
  test('codex login flow completes against mock', async ({ page }) => {
    const redirect = callbackUri(server.baseUrl, 'openai');
    const pkce = newPkce();
    await page.goto(
      authorizeUrl(
        server.vendorUrl('openai', 'oauth/authorize'),
        'fixture-codex-cli-client',
        'openid profile offline_access',
        pkce,
        redirect,
      ),
    );
    // Identifier step first, password step second: two distinct pages.
    await expect(page.getByTestId('identifier-title')).toBeVisible();
    await driveSignIn(page, { until: reachedRedirect(redirect), expectedClient: 'Codex CLI' });

    const code = codeFromRedirect(page.url(), pkce);
    const tokens = await exchangeCode(
      server.vendorUrl('openai', 'oauth/token'),
      'fixture-codex-cli-client',
      code,
      pkce,
      redirect,
    );
    expect(String(tokens.access_token)).toContain('fixture-openai-access-');
    expect(String(tokens.refresh_token)).toContain('fixture-openai-refresh-');

    const report = await server.vendorReport();
    expect(report.consents_approved.openai).toBe(1);
    expect(report.credentials_issued.openai).toBe(1);
  });

  // --- Grok: OpenID Connect discovery + one-step credentials. ---
  test('grok login flow completes against mock', async ({ page }) => {
    const discovery = (await (
      await fetch(server.vendorUrl('xai', '.well-known/openid-configuration'))
    ).json()) as { issuer: string; authorization_endpoint: string; token_endpoint: string };
    expect(discovery.issuer).toBe(server.vendorUrl('xai', '').replace(/\/$/, ''));

    const redirect = callbackUri(server.baseUrl, 'xai');
    const pkce = newPkce();
    await page.goto(
      authorizeUrl(
        discovery.authorization_endpoint,
        'fixture-grok-cli-client',
        'openid profile email offline_access',
        pkce,
        redirect,
      ),
    );
    await expect(page.getByTestId('signin-title')).toBeVisible();
    await driveSignIn(page, { until: reachedRedirect(redirect), expectedClient: 'Grok CLI' });
    const tokens = await exchangeCode(
      discovery.token_endpoint,
      'fixture-grok-cli-client',
      codeFromRedirect(page.url(), pkce),
      pkce,
      redirect,
    );
    expect(String(tokens.access_token)).toContain('fixture-xai-access-');
    expect(tokens.email).toBe(FIXTURE_EMAIL);
    expect((await server.vendorReport()).sign_ins.xai).toBe(1);
  });

  // --- Gemini: escalation-first, then session + CLI login with no password. ---
  test('gemini login flow completes against mock', async ({ page, context }) => {
    const redirect = callbackUri(server.baseUrl, 'google');

    // The automation stops here: Google's sign-in is the operator's step.
    await page.goto(server.vendorUrl('google', 'signin'));
    await expect(page.getByTestId('identifier-title')).toBeVisible();
    expect((await server.vendorReport()).sign_ins.google).toBeUndefined();

    // The operator signs in, in this same browser context (the real window).
    await driveSignIn(page, {
      until: async p => (await p.getByTestId('account-chip').count()) > 0,
    });
    await expect(page.getByTestId('account-chip')).toHaveText(FIXTURE_EMAIL);
    const signInsAfterOperator = (await server.vendorReport()).sign_ins.google;
    expect(signInsAfterOperator).toBe(1);

    // With the session in place the CLI login needs only chooser + consent.
    const pkce = newPkce();
    await page.goto(
      authorizeUrl(
        server.vendorUrl('google', 'oauth/authorize'),
        'fixture-gemini-cli-client',
        'cloud-platform userinfo.email userinfo.profile',
        pkce,
        redirect,
      ),
    );
    await expect(page.getByTestId('chooser-title')).toBeVisible();
    await driveSignIn(page, {
      until: reachedRedirect(redirect),
      expectedClient: 'Gemini CLI',
      account: FIXTURE_EMAIL,
    });
    const tokens = await exchangeCode(
      server.vendorUrl('google', 'oauth/token'),
      'fixture-gemini-cli-client',
      codeFromRedirect(page.url(), pkce),
      pkce,
      redirect,
    );
    expect(tokens.refresh_token).toBe('fixture-google-refresh-stable');
    expect((await server.vendorReport()).sign_ins.google).toBe(signInsAfterOperator);

    // The session cookie is captured, with the device-bound marker present.
    const names = (await context.cookies()).map(c => c.name);
    expect(names).toContain('vendor_google_sid');
    expect(names).toContain('google_dbsc_bound');
  });

  // --- Copilot: sudo re-entry + fine-grained token form. ---
  test('copilot login flow completes against mock', async ({ page }) => {
    await page.goto(server.vendorUrl('github', 'settings/personal-access-tokens/new'));
    await expect(page.getByTestId('signin-title')).toBeVisible();
    await driveSignIn(page, {
      until: async p => (await p.getByTestId('pat-form-title').count()) > 0,
    });

    await page.getByTestId('pat-name').fill('agent-harbor-copilot');
    await page.getByTestId('pat-expiration').fill('365');
    await page.getByTestId('pat-permission-copilot-requests').check();
    await page.getByTestId('pat-generate').click();

    await expect(page.getByTestId('pat-created-title')).toBeVisible();
    const token = await page.getByTestId('pat-token').innerText();
    expect(token).toContain('github_pat_FIXTURE_');
    expect(await page.getByTestId('pat-permission').allInnerTexts()).toEqual(['copilot_requests']);

    const call = await fetch(server.vendorUrl('github', 'api/copilot'), {
      headers: { authorization: `Bearer ${token}` },
    });
    expect(call.status).toBe(200);
    // Sign-in plus sudo re-entry: two password submissions for one token.
    const report = await server.vendorReport();
    expect(report.sign_ins.github).toBe(2);
    expect(report.credentials_issued.github).toBe(1);
  });

  // --- Cursor: dashboard API key, and the CLI native-login approval + poll. ---
  test('cursor login flow completes against mock', async ({ page, browser }) => {
    // API key.
    await page.goto(server.vendorUrl('cursor', 'dashboard/api-keys'));
    await driveSignIn(page, {
      until: async p => (await p.getByTestId('api-keys-title').count()) > 0,
    });
    await page.getByTestId('api-key-name').fill('agent-harbor');
    await page.getByTestId('api-key-create').click();
    await expect(page.getByTestId('api-key-created-title')).toBeVisible();
    const key = await page.getByTestId('api-key-token').innerText();
    expect(key).toContain('crsr_fixture_');
    const whoami = await fetch(server.vendorUrl('cursor', 'api/whoami'), {
      headers: { authorization: `Bearer ${key}` },
    });
    expect(whoami.status).toBe(200);

    // Native login in a fresh browser context (a different, signed-out profile).
    const verifier = randomBytes(32).toString('base64url');
    const challenge = createHash('sha256').update(verifier).digest('base64url');
    const uuid = randomBytes(16).toString('base64url');
    const context = await browser.newContext();
    const nativePage = await context.newPage();
    await nativePage.goto(
      server.vendorUrl('cursor', 'loginDeepControl') +
        `?challenge=${challenge}&uuid=${uuid}&mode=login`,
    );
    const pollUrl = server.vendorUrl('cursor', 'auth/poll') + `?uuid=${uuid}&verifier=${verifier}`;
    expect((await fetch(pollUrl)).status).toBe(404); // not approved yet
    await driveSignIn(nativePage, {
      until: async p => (await p.getByTestId('approval-done').count()) > 0,
      expectedClient: 'Cursor CLI',
    });
    const polled = await fetch(pollUrl);
    expect(polled.status).toBe(200);
    const tokens = (await polled.json()) as { accessToken: string; refreshToken: string };
    expect(tokens.accessToken).toContain('fixture-cursor-access-');
    expect((await fetch(pollUrl)).status).toBe(404); // handed out once
    await context.close();
  });
});
