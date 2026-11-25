/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { test, expect } from '@playwright/test';
import { _electron as electron } from 'playwright';
import type { ElectronApplication, Page } from 'playwright';
import * as path from 'path';
import { fileURLToPath } from 'url';
import { resolveElectronExecutable } from './helpers/electron-path';
import { spawnMockServer, type MockServer } from './helpers/mock-server';
import { closeElectronApp, ELECTRON_LAUNCH_TIMEOUT_MS } from './helpers/electron-lifecycle';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

// Chromium flags needed for headless CI environments (NixOS runners)
const ciChromiumArgs = process.env.CI
  ? ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-zygote']
  : [];

/**
 * Static Integration Tests
 *
 * These tests verify that Electron can load and render the WebUI
 * from the mock server serving static CSR build files.
 *
 * Prerequisites:
 * - CSR build must exist in webui/app/dist/client/
 * - Mock server must be built and ready to serve static files
 */

test.describe('Static WebUI Integration', () => {
  let electronApp: ElectronApplication;
  let window: Page;
  let mockServer: MockServer;

  // Console errors are collected from the moment the window exists, NOT from
  // inside the test that asserts on them. The app issues its `/api/v1/*` calls
  // during startup, so a listener attached later in the run observes an empty
  // stream and the assertion passes whatever the app did.
  const consoleErrors: string[] = [];

  test.beforeAll(async () => {
    console.log('Starting mock server...');
    mockServer = await spawnMockServer();
    console.log(`Mock server is ready on port ${mockServer.port}`);

    const electronExecutable = resolveElectronExecutable();

    console.log('Launching Electron...');
    electronApp = await electron.launch({
      executablePath: electronExecutable,
      args: [...ciChromiumArgs, path.join(__dirname, '../dist-electron/index.js')],
      timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
      env: {
        ...process.env,
        NODE_ENV: 'test',
        WEBUI_URL: mockServer.url,
      },
    });

    window = await electronApp.firstWindow();
    window.on('console', msg => {
      if (msg.type() === 'error') {
        consoleErrors.push(msg.text());
      }
    });
    await window.waitForLoadState('domcontentloaded');
  });

  test.afterAll(async () => {
    try {
      await closeElectronApp(electronApp);
    } finally {
      mockServer?.kill();
    }
  });

  test('should load Electron window successfully', async () => {
    expect(window).toBeTruthy();
    const title = await window.title();
    expect(title).toBeTruthy();
  });

  test('should load WebUI from mock server', async () => {
    // Check that we're not on an error page
    const errorText = await window.locator('body').textContent();
    expect(errorText).not.toContain('Failed to load WebUI');

    // Check that the app div exists (created by index.html)
    const appDiv = await window.locator('#app');
    expect(await appDiv.count()).toBe(1);

    // WebUI should render something into #app once hydrated
    await expect(appDiv).not.toBeEmpty({ timeout: 10000 });
  });

  test('should open on the new-conversation page', async () => {
    // The app opens on `/`, the new-conversation page (WHOME-AREQ1): its top
    // bar, the chat column and the left tree sidebar. Asserted on page CONTENT
    // rather than on `#app` being non-empty: `#app` holds only the
    // notifications region (a 94-character `role="region"` div) — the routed
    // page renders as a sibling — so a non-empty `#app` cannot tell a rendered
    // page from a blank window.
    await expect(window.getByTestId('home-top-bar')).toBeVisible({ timeout: 10000 });
    await expect(window.getByTestId('home-chat')).toBeVisible({ timeout: 10000 });
    await expect(window.getByTestId('task-details-task-list-panel')).toBeVisible();
  });

  test('should fetch data from the mock API without console errors', async () => {
    // The API-backed surface, waited for rather than slept on: the dashboard's
    // feed only renders once the sessions request resolves.
    await window.evaluate(() => {
      window.history.pushState({}, '', '/dashboard');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    await expect(window.getByTestId('task-feed')).toBeVisible({ timeout: 10000 });

    // 404s stay filtered out — the static mock does not implement every route,
    // and a missing route is not what this test is about. Anything else on an
    // `/api/v1/` path is a real failure of the request path.
    const apiErrors = consoleErrors.filter(log => log.includes('/api/v1/') && !log.includes('404'));
    expect(apiErrors, `unexpected /api/v1 console errors: ${apiErrors.join(' | ')}`).toEqual([]);
  });

  test('should navigate to settings page', async () => {
    const settingsLink = window.locator('nav[aria-label="Primary"] a[href="/settings"]');

    if ((await settingsLink.count()) > 0) {
      await expect(settingsLink).toBeVisible();
      await settingsLink.evaluate((link: HTMLAnchorElement) => link.click());

      await expect(window).toHaveURL(/\/settings(?:[?#]|$)/);
    }
  });
});
