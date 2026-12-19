/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * GeminiService operations report only what they observed or did
 * (electron-app/src/main/browser-automation/adapters/docs/Gemini-Adapter.md § Gemini-Specific Interface,
 * ChatInterface-Design.md § Error Handling): an operation whose element the page
 * does not show fails instead of resolving empty or as done.
 *
 * Runs the real adapter against a real Chromium page. The tests marked
 * `test.fail()` encode that contract and fail on today's adapter, which resolves
 * without acting; the fix flips them, and Playwright then reports the unexpected
 * pass, so remove the marker with the fix. Record:
 * issues/2026-12-06-gemini-service-operations-resolve-empty-or-as-done-when-the-page-lacks-their-element.org
 */

import { test, expect } from '@playwright/test';
import type { Browser, Page } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import { GeminiAdapter } from '../gemini/index.js';

/**
 * A chat page with Workspace settings that list Drive and no Gmail toggle, and no
 * Gems button.
 */
const CHAT_WITHOUT_GEMS_OR_GMAIL = `<!doctype html><html><body>
  <button data-testid="workspace-settings">Apps</button>
  <div data-testid="workspace-services">
    <button data-testid="workspace-drive" aria-pressed="false"
      onclick="this.setAttribute('aria-pressed', 'true')">Drive</button>
  </div>
</body></html>`;

let browser: Browser;
let page: Page;

test.beforeAll(async () => {
  browser = await launchTestBrowser();
});

test.afterAll(async () => {
  await browser.close();
});

test.beforeEach(async () => {
  page = await browser.newPage();
  await page.setContent(CHAT_WITHOUT_GEMS_OR_GMAIL);
});

test.afterEach(async () => {
  await page.close();
});

test('control: connecting a service the settings list turns it on', async () => {
  await new GeminiAdapter().connectWorkspace(page.mainFrame(), ['drive']);
  await expect(page.locator('[data-testid="workspace-drive"]')).toHaveAttribute(
    'aria-pressed',
    'true',
  );
});

test('listing Gems on a page without the Gems panel does not resolve empty', async () => {
  test.fail();
  await expect(new GeminiAdapter().listGems(page.mainFrame())).rejects.toMatchObject({
    code: expect.stringMatching(/^(ElementNotFound|FeatureNotSupported)$/),
  });
});

test('connecting a service the settings do not show fails with ElementNotFound', async () => {
  test.fail();
  await expect(
    new GeminiAdapter().connectWorkspace(page.mainFrame(), ['gmail']),
  ).rejects.toMatchObject({
    code: 'ElementNotFound',
  });
});
