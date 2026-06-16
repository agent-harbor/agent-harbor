/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { test, expect, _electron as electron } from '@playwright/test';
import { ElectronApplication, Page } from 'playwright';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { resolveElectronExecutable } from './helpers/electron-path';
import { spawnMockServer, type MockServer } from './helpers/mock-server';
import {
  closeElectronApp,
  ELECTRON_LAUNCH_TIMEOUT_MS,
  ELECTRON_TEST_TIMEOUT_MS,
} from './helpers/electron-lifecycle';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

// Chromium flags needed for headless CI environments (NixOS runners)
const ciChromiumArgs = process.env.CI
  ? ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-zygote']
  : [];

let mockServer: MockServer;
let electronApp: ElectronApplication | undefined;
let page: Page;
const errors: string[] = [];
const warnings: string[] = [];

test.setTimeout(ELECTRON_TEST_TIMEOUT_MS);

test.beforeAll(async () => {
  try {
    console.log('Starting mock server...');
    mockServer = await spawnMockServer();
    console.log(`Mock server is ready on port ${mockServer.port}`);

    const electronExecutable = resolveElectronExecutable();

    console.log('Launching Electron...');
    console.log('  Executable:', electronExecutable);

    // Native addon is copied to dist-electron/node_modules by copy-native-addon.sh script.
    // This allows Electron to find it without needing PnP resolution.
    electronApp = await electron.launch({
      executablePath: electronExecutable,
      args: [...ciChromiumArgs, join(__dirname, '../dist-electron/index.js')],
      timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
      env: {
        ...process.env,
        NODE_ENV: 'test',
        WEBUI_URL: mockServer.url,
      },
    });

    console.log('Electron launched, waiting for first window...');
    page = await electronApp.firstWindow();
    console.log('Got first window!');

    page.on('pageerror', error => {
      errors.push(`Page error: ${error.message}\n${error.stack}`);
    });

    page.on('console', msg => {
      const text = msg.text();
      const type = msg.type();

      if (type === 'error') {
        errors.push(`Console error: ${text}`);
      } else if (type === 'warning') {
        warnings.push(`Console warning: ${text}`);
      }
    });

    await page.waitForLoadState('domcontentloaded');
  } catch (error) {
    await closeElectronApp(electronApp);
    mockServer?.kill();
    throw error;
  }
});

test.afterAll(async () => {
  try {
    await closeElectronApp(electronApp);
  } finally {
    mockServer?.kill();
  }
});

test('should launch electron app', async () => {
  // Check that the window exists
  expect(page).toBeTruthy();

  // Check window title
  const title = await page.title();
  expect(title).toBe('Agent Harbor');
});

test('should load the WebUI', async () => {
  // Wait for the app div to be present
  await page.waitForSelector('#app', { timeout: 10000 });

  const appDiv = await page.locator('#app');
  expect(await appDiv.isVisible()).toBe(true);
});

test('should not have console errors', async () => {
  // Wait for app to load and potential errors to surface
  await page.waitForTimeout(5000);

  // Filter out expected errors (API 404s when backend isn't running)
  const unexpectedErrors = errors.filter(err => {
    // Expected: API 404 errors when backend isn't running
    if (
      err.includes('Failed to fetch sessions') ||
      err.includes('Failed to fetch drafts') ||
      err.includes('Failed to refresh sessions')
    ) {
      return false;
    }
    // Expected: 404 for missing resources during load
    if (err.includes('Failed to load resource') && err.includes('404')) {
      return false;
    }
    return true;
  });

  // Log errors and warnings for debugging
  if (errors.length > 0) {
    console.log('\n❌ Errors detected:');
    errors.forEach((err, i) => console.log(`  ${i + 1}. ${err}`));
  }

  if (warnings.length > 0) {
    console.log('\n⚠️  Warnings detected:');
    warnings.forEach((warn, i) => console.log(`  ${i + 1}. ${warn}`));
  }

  // Fail the test only if there are UNEXPECTED errors
  expect(unexpectedErrors, 'No unexpected console errors should be present').toHaveLength(0);
});

test('should expose preload APIs', async () => {
  // Check that agentHarborConfig is available
  const config = await page.evaluate(() => {
    return (window as any).agentHarborConfig;
  });

  expect(config).toBeTruthy();
  expect(config.isElectron).toBe(true);
  expect(config.apiBaseUrl).toBeTruthy();
});
