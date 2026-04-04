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
import { fileURLToPath } from 'url';
import { createRequire } from 'node:module';
import { spawn, execSync, ChildProcess } from 'child_process';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);
const require = createRequire(import.meta.url);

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
 * Resolve Electron executable.
 *
 * On NixOS the npm-installed binary cannot run (dynamic linker mismatch),
 * so prefer the nix-provided path exported by the dev shell.
 */
function resolveElectronExecutable(): string | undefined {
  if (process.env.AH_ELECTRON_PATH) {
    return process.env.AH_ELECTRON_PATH;
  }
  try {
    const binPath = require('electron') as unknown as string;
    return binPath;
  } catch {
    return undefined;
  }
}

/**
 * Wait for a server to be ready by polling a health endpoint.
 */
async function waitForServer(url: string, maxRetries = 60, intervalMs = 100): Promise<void> {
  for (let i = 0; i < maxRetries; i++) {
    try {
      const response = await fetch(url);
      if (response.ok) {
        return;
      }
    } catch {
      // Server not ready yet
    }
    await new Promise(resolve => setTimeout(resolve, intervalMs));
  }
  throw new Error(`Server at ${url} failed to become ready after ${maxRetries * intervalMs}ms`);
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
  mode: async ({}, use) => {
    await use(getTestMode());
  },

  electronApp: async ({ mode }, use) => {
    let mockServer: ChildProcess | null = null;
    let electronApp: ElectronApplication;

    const electronExecutable = resolveElectronExecutable();
    const distElectronPath = join(__dirname, '../../dist-electron/index.js');

    if (mode === 'mock') {
      // Mock mode: Start mock server and use WEBUI_URL override
      console.log('[fixture] Starting in mock mode...');

      // Kill any leftover mock server from a previous test to avoid EADDRINUSE
      if (process.platform === 'linux') {
        try {
          execSync('fuser -k 3001/tcp 2>/dev/null; sleep 0.5', { stdio: 'ignore' });
        } catch {
          // No process on the port — expected
        }
      }

      const mockServerPath = join(__dirname, '../../../webui/mock-server');
      const mockServerScript = join(mockServerPath, 'dist/index.js');

      mockServer = spawn('node', [mockServerScript], {
        cwd: mockServerPath,
        stdio: 'inherit',
        env: { ...process.env, QUIET_MODE: 'true' },
      });

      await waitForServer('http://localhost:3001/health');
      console.log('[fixture] Mock server is ready');

      electronApp = await electron.launch({
        executablePath: electronExecutable,
        args: [...ciChromiumArgs, distElectronPath],
        timeout: 30000,
        env: {
          ...process.env,
          NODE_ENV: 'test',
          WEBUI_URL: 'http://localhost:3001',
        },
      });
    } else {
      // Production mode: Electron spawns ah webui from bundled binary
      console.log('[fixture] Starting in production mode...');
      console.log('[fixture] Electron will spawn ah webui from dist-electron/cli/');

      // Verify bundled binary exists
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
        args: [...ciChromiumArgs, distElectronPath],
        timeout: 30000,
        env: {
          ...process.env,
          NODE_ENV: 'test',
          // No WEBUI_URL - Electron will spawn ah webui from bundled binary
        },
      });

      // In production mode, wait for ah webui to start (via PID file mechanism)
      // The app will show ready status when WebUI is loaded
      console.log('[fixture] Waiting for ah webui subprocess to start...');
    }

    await use(electronApp);

    // Cleanup
    await electronApp.close();
    if (mockServer) {
      mockServer.kill();
    }
  },

  page: async ({ electronApp, mode }, use) => {
    // Wait for the first window
    const page = await electronApp.firstWindow();

    // Wait for app to be ready
    await page.waitForLoadState('domcontentloaded');

    // In production mode, wait longer for ah webui to start and WebUI to load
    if (mode === 'production') {
      // Wait for WebUI to fully load (ah webui subprocess startup + page render)
      await page.waitForSelector('#app', { timeout: 30000 });
      // Give extra time for hydration
      await page.waitForTimeout(2000);
    }

    await use(page);
  },
});

export { expect } from '@playwright/test';
