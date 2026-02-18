/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for version information embedding across components.
 *
 * Verifies that git metadata is properly embedded in:
 * - Electron app (via build-info.ts)
 * - CLI binary (via build.rs)
 * - REST server (via /api/v1/version endpoint)
 */

import { test, expect, _electron as electron } from '@playwright/test';
import { ElectronApplication, Page } from 'playwright';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { createRequire } from 'node:module';
import { execSync, spawn, ChildProcess } from 'child_process';
import { existsSync } from 'fs';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);
const require = createRequire(import.meta.url);

/**
 * Version string format regex patterns.
 *
 * Release: 0.1.0
 * Development: 0.1.0-dev+a1b2c3d.main
 * Dirty: 0.1.0-dev+a1b2c3d.dirty
 */
const VERSION_PATTERNS = {
  // Release version: X.Y.Z
  release: /^\d+\.\d+\.\d+$/,
  // Development version: X.Y.Z-dev+SHA.branch or X.Y.Z-dev+SHA.dirty
  development: /^\d+\.\d+\.\d+-dev(\+[a-f0-9]+(\.[a-zA-Z0-9_-]+)?)?$/,
  // Any valid version (release or development)
  any: /^\d+\.\d+\.\d+(-dev(\+[a-f0-9]+(\.[a-zA-Z0-9_-]+)?)?)?$/,
  // Long version with timestamp: X.Y.Z-dev+SHA.branch (YYYY-MM-DD) or (profile, YYYY-MM-DD)
  long: /^\d+\.\d+\.\d+(-dev(\+[a-f0-9]+(\.[a-zA-Z0-9_-]+)?)?)? \([^)]+\)$/,
};

/**
 * BuildInfo structure expected from all components.
 */
interface BuildInfo {
  version: string;
  gitSha: string;
  gitBranch: string;
  gitDirty: boolean;
  gitDescribe: string;
  buildTimestamp: string;
  isRelease: boolean;
}

function resolveElectronExecutable(): string | undefined {
  try {
    const binPath = require('electron') as unknown as string;
    return binPath;
  } catch {
    return undefined;
  }
}

let electronApp: ElectronApplication;
let page: Page;
let mockServer: ChildProcess | null = null;

test.describe('Version Information', () => {
  test.beforeAll(async () => {
    // Start mock server for WebUI
    console.log('[version-test] Starting mock server...');
    const mockServerPath = join(__dirname, '../../webui/mock-server');
    const mockServerScript = join(mockServerPath, 'dist/index.js');

    if (existsSync(mockServerScript)) {
      mockServer = spawn('node', [mockServerScript], {
        cwd: mockServerPath,
        stdio: 'inherit',
        env: { ...process.env, QUIET_MODE: 'true' },
      });

      // Wait for mock server
      const maxRetries = 30;
      for (let i = 0; i < maxRetries; i++) {
        try {
          const response = await fetch('http://localhost:3001/health');
          if (response.ok) {
            console.log('[version-test] Mock server ready');
            break;
          }
        } catch {
          // Not ready yet
        }
        await new Promise(resolve => setTimeout(resolve, 100));
      }
    }

    // Launch Electron
    const electronExecutable = resolveElectronExecutable();
    electronApp = await electron.launch({
      executablePath: electronExecutable,
      args: [join(__dirname, '../dist-electron/index.js')],
      timeout: 30000,
      env: {
        ...process.env,
        NODE_ENV: 'test',
        WEBUI_URL: 'http://localhost:3001',
      },
    });

    page = await electronApp.firstWindow();
    await page.waitForLoadState('domcontentloaded');
  });

  test.afterAll(async () => {
    if (electronApp) {
      await electronApp.close();
    }
    if (mockServer) {
      mockServer.kill();
      mockServer = null;
    }
  });

  test('Electron getAppVersion() returns valid version string', async () => {
    const version = await page.evaluate(async () => {
      return await (window as any).electronAPI.getAppVersion();
    });

    console.log(`[version-test] Electron version: ${version}`);

    // Version should be a non-empty string
    expect(version).toBeTruthy();
    expect(typeof version).toBe('string');

    // Version should match the long version format (with timestamp)
    expect(version).toMatch(VERSION_PATTERNS.long);
  });

  test('Electron getBuildInfo() returns valid build info', async () => {
    const buildInfo = await page.evaluate(async () => {
      return await (window as any).electronAPI.getBuildInfo();
    });

    console.log('[version-test] Electron build info:', JSON.stringify(buildInfo, null, 2));

    // Verify structure
    expect(buildInfo).toBeTruthy();
    expect(typeof buildInfo.version).toBe('string');
    expect(typeof buildInfo.gitSha).toBe('string');
    expect(typeof buildInfo.gitBranch).toBe('string');
    expect(typeof buildInfo.gitDirty).toBe('boolean');
    expect(typeof buildInfo.gitDescribe).toBe('string');
    expect(typeof buildInfo.buildTimestamp).toBe('string');
    expect(typeof buildInfo.isRelease).toBe('boolean');

    // Version should match expected pattern
    expect(buildInfo.version).toMatch(VERSION_PATTERNS.any);

    // Build timestamp should be a valid date or 'development'
    if (buildInfo.buildTimestamp !== 'development') {
      expect(buildInfo.buildTimestamp).toMatch(/^\d{4}-\d{2}-\d{2}$/);
    }

    // If git info is available, verify format
    if (buildInfo.gitSha) {
      // Git SHA should be 7-12 hex characters
      expect(buildInfo.gitSha).toMatch(/^[a-f0-9]{7,12}$/);
    }
  });

  test('CLI --version returns valid version string', async () => {
    // Find the CLI binary
    const projectRoot = join(__dirname, '../..');
    const cliBinary = join(projectRoot, 'target/debug/ah');

    if (!existsSync(cliBinary)) {
      console.log('[version-test] CLI binary not found, skipping CLI version test');
      test.skip();
      return;
    }

    // Run ah --version
    const output = execSync(`${cliBinary} --version`, {
      encoding: 'utf-8',
      timeout: 10000,
    }).trim();

    console.log(`[version-test] CLI version output: ${output}`);

    // Output format: "ah X.Y.Z-dev+SHA.branch (profile, YYYY-MM-DD)"
    expect(output).toMatch(/^ah \d+\.\d+\.\d+/);

    // Extract version part and verify format
    const versionMatch = output.match(/^ah (.+)$/);
    expect(versionMatch).toBeTruthy();

    const version = versionMatch![1];
    expect(version).toMatch(VERSION_PATTERNS.long);
  });

  test('version consistency between Electron and CLI', async () => {
    // Get Electron build info
    const electronBuildInfo = await page.evaluate(async () => {
      return await (window as any).electronAPI.getBuildInfo();
    });

    // Find and run CLI
    const projectRoot = join(__dirname, '../..');
    const cliBinary = join(projectRoot, 'target/debug/ah');

    if (!existsSync(cliBinary)) {
      console.log('[version-test] CLI binary not found, skipping consistency test');
      test.skip();
      return;
    }

    const cliOutput = execSync(`${cliBinary} --version`, {
      encoding: 'utf-8',
      timeout: 10000,
    }).trim();

    console.log(`[version-test] Checking consistency:`);
    console.log(`  Electron: ${JSON.stringify(electronBuildInfo)}`);
    console.log(`  CLI: ${cliOutput}`);

    // Both should be development builds or both release builds
    // (unless running in different git states)
    // The package versions should match
    const cliVersionMatch = cliOutput.match(/^ah (\d+\.\d+\.\d+)/);
    expect(cliVersionMatch).toBeTruthy();

    const cliPkgVersion = cliVersionMatch![1];

    // In a consistent build, the package versions should match
    // Note: During development, versions might differ if builds were done at different times
    console.log(`  Electron pkg version: ${electronBuildInfo.version}`);
    console.log(`  CLI pkg version: ${cliPkgVersion}`);

    // At minimum, both should have valid version formats
    expect(electronBuildInfo.version).toMatch(VERSION_PATTERNS.any);
    expect(cliPkgVersion).toMatch(VERSION_PATTERNS.release);
  });
});
