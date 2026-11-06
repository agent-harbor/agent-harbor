/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `test_hub_signed_out_page_goes_to_sign_in_and_back` — WSIGN-AREQ1
 * (specs/WebUI-PRD.md). The operator's decision of 2026-11-05, verbatim:
 * "Hitting any page on the hub when I'm not authenticated should take me to a
 * login screen (including the home page). Once I log in, I should reach the
 * original page I've requested." Before it, the hub's home page showed
 * "Something went wrong".
 *
 * Everything is real (`./sign-in-hub.ts`): an `ah server start` hub of this
 * test's own, with REST authentication on and its password set. For each page
 * (the dashboard, a task page with a query and a fragment, and the settings
 * page) a fresh, signed-out browser context opens it, lands on the password
 * form with the page as `next`, never sees the error boundary, signs in, and
 * arrives on the page asked for. A `next` that names another origin lands on
 * `/` instead.
 */

import { expect, test, type Browser } from '@playwright/test';

import { TestLog, removeRoot, tempRoot } from '../shf-m14/fleet-harness';
import { HUB_PASSWORD, startSignInHub } from './sign-in-hub';

/** Open `target` signed out, sign in, and return the URL the browser lands on. */
async function signInFrom(
  browser: Browser,
  base: string,
  target: string,
  log: TestLog,
): Promise<{ landed: string; sawCrash: boolean }> {
  const context = await browser.newContext();
  try {
    const page = await context.newPage();
    page.on('pageerror', error => log.record(`pageerror on ${target}: ${String(error)}`));
    await page.goto(`${base}${target}`, { waitUntil: 'domcontentloaded' });
    await expect(page).toHaveURL(/\/auth\/password(\?|$)/, { timeout: 60_000 });
    const sawCrash = (await page.getByText('Something went wrong').count()) > 0;
    log.record(`${target} went to ${page.url()}`);
    await page.locator('#webui-password').fill(HUB_PASSWORD);
    await page.getByRole('button', { name: 'Sign in' }).click();
    await page.waitForURL(url => !url.pathname.startsWith('/auth/'), { timeout: 60_000 });
    const url = new URL(page.url());
    return { landed: `${url.pathname}${url.search}${url.hash}`, sawCrash };
  } finally {
    await context.close();
  }
}

test('test_hub_signed_out_page_goes_to_sign_in_and_back', async ({ browser }) => {
  const log = new TestLog('test_hub_signed_out_page_goes_to_sign_in_and_back', 'sign-in');
  const root = tempRoot('sign-in-gate');
  let stop: () => Promise<void> = async () => undefined;
  try {
    const hub = await startSignInHub(root, log);
    stop = () => hub.proc.stop();

    for (const target of ['/', '/tasks/01JSIGNINGATETESTTASK?at=1#moment-3', '/settings']) {
      const { landed, sawCrash } = await signInFrom(browser, hub.restBase, target, log);
      expect(sawCrash, `${target} showed the error boundary`).toBe(false);
      expect(landed, `after signing in from ${target}`).toBe(target);
    }

    // The redirect carries the page as `next`, on this origin only.
    const context = await browser.newContext();
    try {
      const page = await context.newPage();
      await page.goto(`${hub.restBase}/settings?tab=a#b`, { waitUntil: 'domcontentloaded' });
      await expect(page).toHaveURL(
        `${hub.restBase}/auth/password?next=${encodeURIComponent('/settings?tab=a#b')}`,
        { timeout: 60_000 },
      );
    } finally {
      await context.close();
    }

    // A `next` naming another origin is ignored: sign-in lands on `/`.
    const foreign = await browser.newContext();
    try {
      const page = await foreign.newPage();
      await page.goto(
        `${hub.restBase}/auth/password?next=${encodeURIComponent('//evil.example/steal')}`,
        { waitUntil: 'domcontentloaded' },
      );
      await page.locator('#webui-password').fill(HUB_PASSWORD);
      await page.getByRole('button', { name: 'Sign in' }).click();
      await expect(page).toHaveURL(`${hub.restBase}/`, { timeout: 60_000 });
    } finally {
      await foreign.close();
    }
    log.record('every signed-out page went to sign-in and back; a foreign next went to /');
  } catch (error) {
    log.record(`failed: ${String(error)}`);
    console.error(`sign-in gate test failed; ${log.context()}`);
    throw error;
  } finally {
    await stop();
    removeRoot(root);
  }
});
