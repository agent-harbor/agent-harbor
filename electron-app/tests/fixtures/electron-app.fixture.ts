/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Shared Electron app fixture for integration tests.
 *
 * This fixture supports two modes:
 * - mock: Uses mock server with WEBUI_URL override (fast, for CI)
 * - production: Uses bundled ah binary (simulates real app bundle)
 *
 * The mode is determined by the ELECTRON_TEST_MODE environment variable.
 */

import { test as base, _electron as electron } from '@playwright/test';
import type { ElectronApplication, Page } from 'playwright';
import { join, dirname } from 'path';
import { mkdtemp, rm } from 'fs/promises';
import { tmpdir } from 'os';
import { fileURLToPath } from 'url';
import { resolveElectronExecutable } from '../helpers/electron-path';
import { spawnMockServer, type MockServer } from '../helpers/mock-server';
import { closeElectronApp, ELECTRON_LAUNCH_TIMEOUT_MS } from '../helpers/electron-lifecycle';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

// Chromium flags needed for headless CI environments (NixOS runners)
const ciChromiumArgs = process.env.CI
  ? ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-zygote']
  : [];

// Test mode: 'mock' (default) or 'production'
export type TestMode = 'mock' | 'production';

export interface ElectronFixture {
  electronApp: ElectronApplication;
  page: Page;
  mode: TestMode;
}

/**
 * Get the test mode from environment variable.
 */
export function getTestMode(): TestMode {
  const mode = process.env.ELECTRON_TEST_MODE;
  if (mode === 'production') {
    return 'production';
  }
  return 'mock';
}

/**
 * Extended test with Electron app fixture.
 *
 * Usage:
 *   import { test, expect } from './fixtures/electron-app.fixture';
 *   test('my test', async ({ electronApp, page, mode }) => { ... });
 */
export const test = base.extend<ElectronFixture>({
  mode: async ({ browserName: _browserName }, use) => {
    await use(getTestMode());
  },

  electronApp: async ({ mode }, use) => {
    let mockServer: MockServer | null = null;
    let electronApp: ElectronApplication | undefined;
    let userDataDir: string | null = null;

    const electronExecutable = resolveElectronExecutable();
    const distElectronPath = join(__dirname, '../../dist-electron/index.js');

    try {
      userDataDir = await mkdtemp(join(tmpdir(), 'ah-electron-test-'));
      const userDataArg = `--user-data-dir=${userDataDir}`;

      if (mode === 'mock') {
        // Mock mode: Start mock server on dynamic port and use WEBUI_URL override.
        console.log('[fixture] Starting in mock mode...');
        mockServer = await spawnMockServer();
        console.log(`[fixture] Mock server is ready on port ${mockServer.port}`);

        electronApp = await electron.launch({
          executablePath: electronExecutable,
          args: [...ciChromiumArgs, distElectronPath, userDataArg],
          timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
          env: {
            ...process.env,
            NODE_ENV: 'test',
            WEBUI_URL: mockServer.url,
          },
        });
      } else {
        // Production mode: Electron spawns ah webui from bundled binary.
        console.log('[fixture] Starting in production mode...');
        console.log('[fixture] Electron will spawn ah webui from dist-electron/cli/');

        // Verify bundled binary exists.
        const { existsSync } = await import('fs');
        const bundledBinary = join(__dirname, '../../dist-electron/cli', 'ah');

        if (!existsSync(bundledBinary)) {
          throw new Error(
            `Bundled binary not found at ${bundledBinary}. ` +
              `Run 'just manual-test-electron-production' first to build and copy the binary.`,
          );
        }

        console.log(`[fixture] Using bundled binary: ${bundledBinary}`);

        electronApp = await electron.launch({
          executablePath: electronExecutable,
          args: [...ciChromiumArgs, distElectronPath, userDataArg],
          timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
          env: {
            ...process.env,
            NODE_ENV: 'test',
            // No WEBUI_URL - Electron will spawn ah webui from bundled binary.
          },
        });

        // In production mode, wait for ah webui to start (via PID file mechanism).
        // The app will show ready status when WebUI is loaded.
        console.log('[fixture] Waiting for ah webui subprocess to start...');
      }

      await use(electronApp);
    } finally {
      await closeElectronApp(electronApp);
      if (mockServer) {
        mockServer.kill();
      }
      if (userDataDir) {
        await rm(userDataDir, { recursive: true, force: true });
      }
    }
  },

  page: async ({ electronApp, mode }, use) => {
    // Wait for the first window
    const page = await electronApp.firstWindow();

    // The Electron window may already be past domcontentloaded by the time
    // firstWindow() resolves. The stable readiness contract for both the mock
    // WebUI and production WebUI is the mounted app root.
    await page.waitForSelector('#app', { timeout: mode === 'production' ? 30000 : 15000 });

    if (mode === 'production') {
      // Give extra time for hydration after the bundled ah webui subprocess
      // serves the static shell.
      await page.waitForTimeout(2000);
    }

    await use(page);
  },
});

export { expect } from '@playwright/test';
