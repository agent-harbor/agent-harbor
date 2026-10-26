/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * HBR2: Gemini's login check tells a signed-in page from a signed-out one
 * (`specs/Encrypted-Chat-History-Database.md` §6.5).
 *
 * Real headless Chromium and the real `GeminiAdapter.verifyLogin`, against
 * the fixtures of `gemini-login-fixtures.ts`, which follow the structure of
 * the live pages with invented identities. The pages are served from their
 * real origins (gemini.google.com, accounts.google.com, consent.google.com)
 * by request routing, which is the only stand-in: the live pages need a real
 * Google account and network access, and every other request is refused. No
 * mocks of the code under test.
 */

import { test, expect } from '@playwright/test';
import type { Browser, BrowserContext, Page } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import { GeminiAdapter } from '../gemini/index.js';
import { classifyGeminiLoginHost } from '../gemini/login-check.js';
import {
  ACCOUNTS_SIGN_IN_PAGE,
  CONSENT_PAGE,
  GEMINI_APP_URL,
  SIGNED_IN_EMPTY_PAGE,
  SIGNED_IN_USERNAME,
  SIGNED_OUT_LANDING_PAGE,
  STALE_SESSION_PAGE,
  serveGemini,
} from './gemini-login-fixtures.js';

test.describe('Gemini login check (real Chromium)', () => {
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;

  test.beforeAll(async () => {
    browser = await launchTestBrowser();
  });

  test.afterAll(async () => {
    await browser?.close();
  });

  test.beforeEach(async () => {
    context = await browser.newContext();
    page = await context.newPage();
  });

  test.afterEach(async () => {
    await context?.close();
  });

  test('gemini_verify_login_rejects_signed_out_page', async () => {
    // Signed out: the landing Gemini serves to a visitor without a session.
    // Its sign-in invitation mentions the Google Account, which must not pass
    // for the account control.
    await serveGemini(context, { 'gemini.google.com/app': SIGNED_OUT_LANDING_PAGE });
    await page.goto(GEMINI_APP_URL);
    expect(await new GeminiAdapter().verifyLogin(page.mainFrame())).toEqual({
      status: 'not_authenticated',
    });

    // Signed in: the account control names the account.
    await context.unrouteAll();
    await serveGemini(context, { 'gemini.google.com/app': SIGNED_IN_EMPTY_PAGE });
    await page.goto(GEMINI_APP_URL);
    expect(await new GeminiAdapter().verifyLogin(page.mainFrame())).toEqual({
      status: 'authenticated',
      username: SIGNED_IN_USERNAME,
    });
  });

  test('a page showing both the account and a sign-in control is signed out', async () => {
    // The Google session is valid but Gemini's is not (rotated cookies).
    await serveGemini(context, { 'gemini.google.com/app': STALE_SESSION_PAGE });
    await page.goto(GEMINI_APP_URL);
    expect((await new GeminiAdapter().verifyLogin(page.mainFrame())).status).toBe(
      'not_authenticated',
    );
  });

  test('accounts.google.com is signed out; another Google host is unknown', async () => {
    await serveGemini(context, {
      'accounts.google.com/v3/signin/identifier': ACCOUNTS_SIGN_IN_PAGE,
      'consent.google.com/ml': CONSENT_PAGE,
    });
    await page.goto(
      'https://accounts.google.com/v3/signin/identifier?continue=https%3A%2F%2Fgemini.google.com%2Fapp',
    );
    expect((await new GeminiAdapter().verifyLogin(page.mainFrame())).status).toBe(
      'not_authenticated',
    );
    await page.goto('https://consent.google.com/ml?continue=https://gemini.google.com/app');
    expect((await new GeminiAdapter().verifyLogin(page.mainFrame())).status).toBe('unknown');
  });

  test('host classification', () => {
    expect(classifyGeminiLoginHost('https://accounts.google.com/ServiceLogin')).toBe(
      'sign-in-flow',
    );
    expect(classifyGeminiLoginHost('https://consent.google.com/ml')).toBe('other-google');
    expect(classifyGeminiLoginHost('https://www.google.co.uk/')).toBe('other-google');
    expect(classifyGeminiLoginHost('https://gemini.google.com/app')).toBe('inspect-page');
    // A non-Google host serving the page (a fixture, a proxy) is read in-page.
    expect(classifyGeminiLoginHost('http://127.0.0.1:4100/gemini')).toBe('inspect-page');
    expect(classifyGeminiLoginHost('about:blank')).toBe('inspect-page');
  });
});
