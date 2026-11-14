/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `e2e_webui_sign_in_keep_signed_in_request` — WSIGN-AREQ2 and WSIGN-AREQ4
 * (specs/WebUI-PRD.md). The operator, 2026-11-06: "I think there should be an
 * option 'Keep me signed in' on the login page."
 *
 * Everything is real (`./sign-in-hub.ts`): an `ah server start` hub of this
 * test's own, with REST authentication on and its password set. A browser
 * signs in twice, each time in a fresh context: once with the box left as it
 * starts (unchecked), once with it checked. The test reads the request body
 * the page sent and the cookie the hub set:
 *
 * - unchecked: the body is the password alone, and the cookie is a session
 *   cookie (no expiry), so it ends with the browser;
 * - checked: the body says `keepSignedIn: true`, and the cookie lasts days.
 *
 * Whether the session outlives a hub restart is the server's test
 * (`crates/ah-rest-server/tests/webui_sessions.rs`).
 */

import { expect, test, type Browser } from '@playwright/test';

import { TestLog, removeRoot, tempRoot } from '../shf-m14/fleet-harness';
import { HUB_PASSWORD, startSignInHub } from './sign-in-hub';

const PASSWORD_ROUTE = '/api/v1/auth/password/session';
const COOKIE = 'ah_ui_session';
const ONE_DAY_S = 24 * 60 * 60;

/** Sign in, checking the box when `keep`; return the request body and the cookie. */
async function signIn(browser: Browser, base: string, keep: boolean) {
  const context = await browser.newContext();
  try {
    const page = await context.newPage();
    await page.goto(`${base}/auth/password`, { waitUntil: 'domcontentloaded' });
    const box = page.getByRole('checkbox', { name: /Keep me signed in on this device/ });
    await expect(box).not.toBeChecked();
    if (keep) {
      await box.check();
    }
    await page.locator('#webui-password').fill(HUB_PASSWORD);
    const request = page.waitForRequest(
      req => req.url().endsWith(PASSWORD_ROUTE) && req.method() === 'POST',
    );
    await page.getByRole('button', { name: 'Sign in' }).click();
    const body = JSON.parse((await request).postData() ?? '{}') as Record<string, unknown>;
    await expect(page).toHaveURL(`${base}/`, { timeout: 60_000 });
    const cookie = (await context.cookies(base)).find(entry => entry.name === COOKIE);
    // Nothing about the choice is stored by the page.
    const stored = await page.evaluate(() => ({
      local: Object.keys(localStorage).filter(key => /keep|sign/i.test(key)),
      session: Object.keys(sessionStorage).filter(key => /keep|sign/i.test(key)),
    }));
    return { body, cookie, stored };
  } finally {
    await context.close();
  }
}

test('e2e_webui_sign_in_keep_signed_in_request', async ({ browser }) => {
  const log = new TestLog('e2e_webui_sign_in_keep_signed_in_request', 'sign-in');
  const root = tempRoot('sign-in-keep');
  let stop: () => Promise<void> = async () => undefined;
  try {
    const hub = await startSignInHub(root, log);
    stop = () => hub.proc.stop();

    const brief = await signIn(browser, hub.restBase, false);
    log.record(
      `unchecked: body keys ${Object.keys(brief.body)}, cookie expires ${brief.cookie?.expires}`,
    );
    expect(brief.body).toEqual({ password: HUB_PASSWORD });
    expect(brief.cookie, 'the hub set the session cookie').toBeDefined();
    expect(brief.cookie?.httpOnly).toBe(true);
    expect(brief.cookie?.sameSite).toBe('Strict');
    // A session cookie: Playwright reports no expiry as -1.
    expect(brief.cookie?.expires).toBe(-1);

    const kept = await signIn(browser, hub.restBase, true);
    log.record(
      `checked: body keys ${Object.keys(kept.body)}, cookie expires ${kept.cookie?.expires}`,
    );
    expect(kept.body).toEqual({ password: HUB_PASSWORD, keepSignedIn: true });
    expect(kept.cookie, 'the hub set the session cookie').toBeDefined();
    expect(kept.cookie?.expires ?? 0).toBeGreaterThan(Date.now() / 1000 + ONE_DAY_S);

    expect(brief.stored).toEqual({ local: [], session: [] });
    expect(kept.stored).toEqual({ local: [], session: [] });
  } catch (error) {
    log.record(`failed: ${String(error)}`);
    console.error(`keep-signed-in test failed; ${log.context()}`);
    throw error;
  } finally {
    await stop();
    removeRoot(root);
  }
});
