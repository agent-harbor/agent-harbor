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

  test.fixme('should render the dashboard (hydration skipped in this environment)', async () => {
    // Wait for hydration and ensure root app has content
    const appDiv = window.locator('#app');
    await expect(appDiv).not.toBeEmpty({ timeout: 10000 });
  });

  test.fixme('should fetch data from mock API (app exits without real WebUI/backend)', async () => {
    // Wait for API data to load
    await window.waitForTimeout(2000);

    // Check for session cards (if any sessions exist in mock data)
    // Or check for "no sessions" message
    const body = await window.locator('body').textContent();
    expect(body).toBeTruthy();

    // Verify no console errors about failed API calls
    const logs: string[] = [];
    window.on('console', msg => {
      if (msg.type() === 'error') {
        logs.push(msg.text());
      }
    });

    await window.waitForTimeout(1000);

    // Filter out expected errors (e.g., CORS, dev server notifications)
    const apiErrors = logs.filter(log => log.includes('/api/v1/') && !log.includes('404'));
    expect(apiErrors.length).toBe(0);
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
