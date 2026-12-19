/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ClaudeService operations report only what they observed or did
 * (electron-app/src/main/browser-automation/adapters/docs/Claude-Adapter.md § Claude-Specific Interface,
 * ChatInterface-Design.md § Error Handling): an operation whose element the page
 * does not show fails with ElementNotFound instead of resolving empty or as done.
 *
 * Runs the real adapter against a real Chromium page. The tests marked
 * `test.fail()` encode that contract and fail on today's adapter, which resolves
 * without acting; the fix flips them, and Playwright then reports the unexpected
 * pass, so remove the marker with the fix. Record:
 * issues/2026-12-06-claude-service-operations-resolve-as-done-when-the-page-lacks-their-element.org
 */

import { test, expect } from '@playwright/test';
import type { Browser, Page } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import { ClaudeAdapter } from '../claude/index.js';

/** A chat page holding one artifact, `art-1`, and no project selector. */
const CHAT_WITH_ONE_ARTIFACT = `<!doctype html><html><body>
  <div data-testid="artifact-container" data-artifact-id="art-1" data-artifact-type="react">
    <span data-testid="artifact-title">Counter</span>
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
  await page.setContent(CHAT_WITH_ONE_ARTIFACT);
});

test.afterEach(async () => {
  await page.close();
});

test('control: the artifact the page shows is listed', async () => {
  const artifacts = await new ClaudeAdapter().listArtifacts(page.mainFrame());
  expect(artifacts.map(a => a.id)).toEqual(['art-1']);
});

test('opening an artifact the chat does not hold fails with ElementNotFound', async () => {
  test.fail();
  await expect(
    new ClaudeAdapter().openArtifact(page.mainFrame(), 'no-such-artifact'),
  ).rejects.toMatchObject({
    code: 'ElementNotFound',
  });
});

test('running an artifact the chat does not hold fails with ElementNotFound', async () => {
  test.fail();
  await expect(
    new ClaudeAdapter().runArtifact(page.mainFrame(), 'no-such-artifact'),
  ).rejects.toMatchObject({
    code: 'ElementNotFound',
  });
});

test('listing projects on a page without the project list fails with ElementNotFound', async () => {
  test.fail();
  await expect(new ClaudeAdapter().listProjects(page.mainFrame())).rejects.toMatchObject({
    code: 'ElementNotFound',
  });
});

test('reading connector status on a page without the connector list does not resolve empty', async () => {
  test.fail();
  await expect(new ClaudeAdapter().mcpStatus(page.mainFrame())).rejects.toMatchObject({
    code: expect.stringMatching(/^(ElementNotFound|FeatureNotSupported)$/),
  });
});
