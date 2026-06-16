/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WebUI Loading Integration Tests
 *
 * These tests verify that the Electron app can properly load the WebUI
 * in both development (mock server) and production (bundled binary) modes.
 *
 * Run with:
 *   yarn test --project=electron-mock     # Mock server mode (fast, CI)
 *   yarn test --project=electron-production  # Production bundle mode
 */

import { test, expect } from './fixtures/electron-app.fixture';
import { ELECTRON_TEST_TIMEOUT_MS } from './helpers/electron-lifecycle';

// Each test launches Electron; cold starts under aggregate load can exceed the
// default 60s project timeout before the test body begins.
test.setTimeout(ELECTRON_TEST_TIMEOUT_MS);

test.describe('WebUI Loading', () => {
  test('should launch Electron window', async ({ electronApp, page, mode }) => {
    console.log(`[test] Running in ${mode} mode`);

    expect(page).toBeTruthy();
    const title = await page.title();
    expect(title).toBe('Agent Harbor');
  });

  test('should load WebUI content', async ({ page, mode }) => {
    console.log(`[test] Checking WebUI content in ${mode} mode`);

    // Wait for the app div to be present and have content
    await page.waitForSelector('#app', { timeout: 15000 });
    const appDiv = page.locator('#app');

    expect(await appDiv.isVisible()).toBe(true);
    await expect(appDiv).not.toBeEmpty({ timeout: 10000 });

    // Should not show error page
    const bodyText = await page.locator('body').textContent();
    expect(bodyText).not.toContain('Failed to start the WebUI server');
    expect(bodyText).not.toContain("bundled 'ah' binary could not be started");
  });

  test('should expose preload APIs', async ({ page }) => {
    const config = await page.evaluate(() => {
      return (window as any).agentHarborConfig;
    });

    expect(config).toBeTruthy();
    expect(config.isElectron).toBe(true);
    expect(config.apiBaseUrl).toBeTruthy();
  });

  test('should have working API connection', async ({ page, mode }) => {
    // Wait for any initial API calls to complete
    await page.waitForTimeout(2000);

    // Check that we can make API calls (sessions endpoint)
    const response = await page.evaluate(async () => {
      const config = (window as any).agentHarborConfig;
      const baseUrl = config?.apiBaseUrl || window.location.origin;
      try {
        const res = await fetch(`${baseUrl}/api/v1/sessions?perPage=10`);
        return { status: res.status, ok: res.ok };
      } catch (e) {
        return { error: (e as Error).message };
      }
    });

    // In mock mode, the mock server should return 200
    // In production mode, the real ah webui should return 200
    if (mode === 'mock') {
      // Mock server may return 404 if endpoint not implemented, but shouldn't error
      expect(response.error).toBeUndefined();
    } else {
      // Production should have working API
      expect(response.ok).toBe(true);
      expect(response.status).toBe(200);
    }
  });

  test('should not have critical console errors', async ({ page }) => {
    const errors: string[] = [];

    page.on('console', msg => {
      if (msg.type() === 'error') {
        errors.push(msg.text());
      }
    });

    // Trigger some app activity
    await page.waitForTimeout(3000);

    // Filter out expected/benign errors
    const criticalErrors = errors.filter(err => {
      // Expected: API 404s during testing
      if (err.includes('Failed to fetch') || err.includes('404')) {
        return false;
      }
      // Expected: Development warnings
      if (err.includes('React') || err.includes('DevTools')) {
        return false;
      }
      return true;
    });

    expect(criticalErrors, 'No critical console errors').toHaveLength(0);
  });
});

test.describe('Mode-specific behavior', () => {
  test('production mode should use bundled binary', async ({ page, mode }) => {
    test.skip(mode !== 'production', 'Only runs in production mode');

    // In production mode, check that we're using the real ah webui
    // by verifying the API returns real data structure
    const response = await page.evaluate(async () => {
      const config = (window as any).agentHarborConfig;
      const baseUrl = config?.apiBaseUrl;
      // Use the correct health endpoint path
      const res = await fetch(`${baseUrl}/api/v1/healthz`);
      return res.ok;
    });

    expect(response).toBe(true);
  });

  test('mock mode should use mock server', async ({ page, mode }) => {
    test.skip(mode !== 'mock', 'Only runs in mock mode');

    // In mock mode, the health endpoint should work at the dynamic port
    const response = await page.evaluate(async () => {
      try {
        const config = (window as any).agentHarborConfig;
        const baseUrl = config?.apiBaseUrl || window.location.origin;
        const res = await fetch(`${baseUrl}/health`);
        return res.ok;
      } catch {
        return false;
      }
    });

    expect(response).toBe(true);
  });
});
