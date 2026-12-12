/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { defineConfig } from '@playwright/test';

const ELECTRON_PROJECT_TIMEOUT_MS = 120_000;

process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE ??= '146.0.7480.0';

export default defineConfig({
  testDir: './',
  testMatch: ['tests/**/*.spec.ts', 'src/**/__tests__/**/*.test.ts'],
  // Ignore live tests by default (they require manual login and may use API credits)
  testIgnore: ['**/live-*.test.ts'],
  fullyParallel: false,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 2 : 0,
  workers: 1,
  reporter: 'list',
  timeout: 30000,

  use: {
    // A developer's own locale never changes a test's result (specs/Localization.md § Tests).
    locale: 'en-US',
    trace: 'on-first-retry',
    screenshot: 'only-on-failure',
  },

  projects: [
    {
      name: 'electron',
      testMatch: 'tests/**/*.spec.ts',
      // Default: uses mock server (WEBUI_URL override)
      // Electron tests need extra time for app launch + mock server startup
      timeout: ELECTRON_PROJECT_TIMEOUT_MS,
    },
    {
      name: 'electron-mock',
      testMatch: 'tests/**/*.spec.ts',
      timeout: ELECTRON_PROJECT_TIMEOUT_MS,
      use: {
        // Mock server mode (fast, for CI)
      },
    },
    {
      name: 'electron-production',
      testMatch: 'tests/**/*.spec.ts',
      timeout: ELECTRON_PROJECT_TIMEOUT_MS, // Production mode needs more time for ah webui startup
      use: {
        // Production mode: Electron spawns ah webui from bundled binary
        // Set via ELECTRON_TEST_MODE=production
      },
    },
    {
      name: 'unit',
      testMatch: 'src/**/__tests__/**/*.test.ts',
      testIgnore: ['**/live-*.test.ts'],
    },
    {
      name: 'live',
      testMatch: 'src/**/live-*.test.ts',
      testIgnore: [],
      timeout: 60000, // Live tests need more time for page load and API responses
      retries: 0, // Don't retry live tests (to avoid API rate limits)
    },
  ],
});
