/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * M0 verification — `e2e_mock_provider_serves_login_and_mints_token`.
 *
 * Drives REAL Chromium (via Playwright) against the hermetic
 * `ah-cred-test-server`: it serves each provider-class login page and completes
 * navigate → submit → token, and the expiry / 2FA / email / failure scripting
 * toggles observably change the browser-visible outcome. No network, no real
 * provider — the only backend is the mock binary this spec spawns.
 */

import { test, expect } from '@playwright/test';
import { CredMockServer, type ProviderClass } from './support/mock-server';

let server: CredMockServer;

test.beforeAll(async () => {
  server = await CredMockServer.start();
});

test.afterAll(async () => {
  await server?.stop();
});

test.describe.configure({ mode: 'serial' });

test.describe('e2e_mock_provider_serves_login_and_mints_token', () => {
  test.beforeEach(async () => {
    // Reset toggles to defaults before each scenario.
    await server.setConfig({});
    await server.reset();
  });

  test('e2e_mock_provider_serves_login_and_mints_token', async ({ page }) => {
    // --- 1. Every provider class serves a login page and mints a token. ---
    // password / webauthn / oauth complete in-page; email + totp are covered
    // by dedicated steps below.
    const directClasses: ProviderClass[] = ['password', 'webauthn', 'oauth'];
    for (const providerClass of directClasses) {
      await page.goto(server.loginUrl(providerClass));
      await expect(page.getByTestId('login-title')).toBeVisible();

      if (providerClass === 'password') {
        await page.getByTestId('username').fill('dev@example.com');
        await page.getByTestId('password').fill('correct horse battery staple');
        await page.getByTestId('submit').click();
      } else if (providerClass === 'webauthn') {
        await page.getByTestId('webauthn-submit').click();
      } else {
        await page.getByTestId('oauth-authorize').click();
      }

      await expect(page.getByTestId('login-success')).toBeVisible();
      const token = await page.getByTestId('minted-token').innerText();
      expect(token).toContain(`mock-${providerClass}-token-`);
    }

    // --- 2. Email-verification path: submit → link → verify → token. ---
    await page.goto(server.loginUrl('email'));
    await page.getByTestId('username').fill('dev@example.com');
    await page.getByTestId('submit').click();
    await expect(page.getByTestId('email-sent')).toBeVisible();
    await page.getByTestId('verify-link').click();
    await expect(page.getByTestId('login-success')).toBeVisible();
    expect(await page.getByTestId('minted-token').innerText()).toContain('mock-email-token-');
  });

  test('expiry toggle backdates the minted token expiry', async ({ page }) => {
    await server.setConfig({ expired: true });
    await page.goto(server.loginUrl('password'));
    await page.getByTestId('username').fill('u');
    await page.getByTestId('password').fill('p');
    await page.getByTestId('submit').click();
    await expect(page.getByTestId('login-success')).toBeVisible();
    const expiry = await page.getByTestId('token-expiry').innerText();
    expect(new Date(expiry).getTime()).toBeLessThan(Date.now());
  });

  test('2FA-required toggle inserts the TOTP step before the token', async ({ page }) => {
    await server.setConfig({ require_2fa: true });
    await page.goto(server.loginUrl('password'));
    await page.getByTestId('username').fill('u');
    await page.getByTestId('password').fill('p');
    await page.getByTestId('submit').click();
    // Now on the TOTP step rather than the success page.
    await expect(page.getByTestId('totp-title')).toBeVisible();
    await expect(page.getByTestId('login-success')).toHaveCount(0);
    await page.getByTestId('totp-code').fill('123456');
    await page.getByTestId('totp-submit').click();
    await expect(page.getByTestId('login-success')).toBeVisible();
  });

  test('failure toggle rejects the login with an error', async ({ page }) => {
    await server.setConfig({ failure: true });
    await page.goto(server.loginUrl('password'));
    await page.getByTestId('username').fill('u');
    await page.getByTestId('password').fill('wrong');
    await page.getByTestId('submit').click();
    await expect(page.getByTestId('login-error')).toBeVisible();
    await expect(page.getByTestId('login-success')).toHaveCount(0);
  });
});
