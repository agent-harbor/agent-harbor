/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * HBR2: a backfill that lists nothing tells a signed-out page from an empty
 * account (`specs/Encrypted-Chat-History-Database.md` §6.5).
 *
 * Gemini serves signed-out visitors a usable page with an empty sidebar, and
 * its listing RPC can answer such a page with no rows, so an empty listing is
 * an empty account only after the login check confirms a signed-in page.
 * These tests run the real `backfillThroughPage` with the real
 * `GeminiAdapter` (sidebar scrape, `MaZiqc` listing RPC, `verifyLogin`) in
 * real headless Chromium. The pages of `gemini-login-fixtures.ts` are served
 * from gemini.google.com by request routing, which also answers the listing
 * RPC; that is the only stand-in, because the live endpoint needs a real
 * Google account. The automation host maps the two errors asserted here to
 * the JSON-RPC codes the CLI reports (`-32003` not-authenticated, `-32603`
 * error); `crates/ah-cli/tests/chat_history_backfill_outcomes_e2e.rs` covers
 * that side.
 *
 * `checkLogin` is the adapter's own `verifyLogin`, called once instead of the
 * host's 20-second poll. The test calls `backfillThroughPage` directly, without
 * the login check the host makes before listing, because that is the case the
 * re-check exists for: a page that passed (or raced) the first check.
 */

import { test, expect } from '@playwright/test';
import type { Browser, BrowserContext, Page } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import { GeminiAdapter } from '../gemini/index.js';
import {
  BackfillListingError,
  BackfillNotAuthenticatedError,
  backfillThroughPage,
  type BackfillContext,
} from '../../chat-history/backfill.js';
import {
  GEMINI_APP_URL,
  SIGNED_IN_EMPTY_PAGE,
  SIGNED_OUT_LANDING_PAGE,
  serveGemini,
  type ListingAnswer,
} from './gemini-login-fixtures.js';

test.describe('backfill outcomes (real Chromium)', () => {
  // The sidebar reveal waits out its retries on an empty sidebar (~30 s).
  test.setTimeout(180_000);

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
    context = await browser.newContext({ viewport: { width: 1600, height: 1000 } });
    page = await context.newPage();
  });

  test.afterEach(async () => {
    await context?.close();
  });

  /** Open `html` as gemini.google.com/app and run the page backfill on it. */
  async function backfillPage(html: string, listing: ListingAnswer) {
    await serveGemini(context, { 'gemini.google.com/app': html }, listing);
    await page.goto(GEMINI_APP_URL);
    const adapter = new GeminiAdapter();
    const frame = page.mainFrame();
    const log: string[] = [];
    const ctx: BackfillContext = {
      frame,
      page,
      adapter,
      maxThreads: 50,
      skip: new Set<string>(),
      checkLogin: () => adapter.verifyLogin(frame),
      log: line => log.push(line),
    };
    return { run: () => backfillThroughPage(ctx, 'gemini'), log };
  }

  test('backfill_outcomes_distinguish_signed_out_from_empty', async () => {
    // Signed out: the listing RPC answers with no rows, the sidebar is empty,
    // and the re-check finds the sign-in page. Never ok with zero.
    const signedOut = await backfillPage(SIGNED_OUT_LANDING_PAGE, 'no-rows');
    const failure = await signedOut.run().then(
      result => result,
      (e: unknown) => e,
    );
    expect(failure).toBeInstanceOf(BackfillNotAuthenticatedError);
    expect((failure as BackfillNotAuthenticatedError).listing).toBe('empty');
    expect((failure as BackfillNotAuthenticatedError).loginStatus).toBe('not_authenticated');
    expect(signedOut.log.join('\n')).toContain('login re-check: not_authenticated');

    // Signed in with no conversations: ok, with zero.
    await context.unrouteAll();
    const empty = await backfillPage(SIGNED_IN_EMPTY_PAGE, 'no-rows');
    const result = await empty.run();
    expect(result.discovered).toEqual([]);
    expect(result.threads).toEqual([]);
    expect(result.failures).toEqual([]);
    expect(result.throttledCount).toBe(0);
    expect(empty.log.join('\n')).toContain('login re-check: authenticated');
  });

  test('a listing that got no answer is an error, not an empty account', async () => {
    // Signed in, but the listing RPC fails and the sidebar is empty.
    const unanswered = await backfillPage(SIGNED_IN_EMPTY_PAGE, 'http-error');
    const failure = await unanswered.run().then(
      result => result,
      (e: unknown) => e,
    );
    expect(failure).toBeInstanceOf(BackfillListingError);
    expect((failure as BackfillListingError).loginStatus).toBe('authenticated');
    expect((failure as BackfillListingError).message).toContain(
      'Listing gemini conversations failed',
    );
  });
});
