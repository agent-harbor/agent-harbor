/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Standalone Playwright config for the Credential-Automation mock harness (M0).
 *
 * Unlike the top-level WebUI e2e config, this project has NO dependency on the
 * SolidStart WebUI servers — the only backend is the hermetic
 * `ah-cred-test-server` binary, which each spec spawns itself (see
 * `support/mock-server.ts`). It reuses the repo's Nix-provided Chromium via
 * `PLAYWRIGHT_CHROMIUM_EXECUTABLE`, so it runs anywhere the WebUI e2e suite runs.
 */

import { defineConfig, devices } from '@playwright/test';

// Headless-safe Chromium args. These mirror the CI branch of the top-level
// config and are always applied here because the harness is a headless,
// backend-only pipeline (no visible UI to preserve).
const chromiumArgs = [
  '--no-sandbox',
  '--disable-setuid-sandbox',
  '--disable-gpu',
  '--disable-dev-shm-usage',
  // Chrome 143+ zygote process fails in NixOS CI — disable it.
  '--no-zygote',
  '--disable-features=VizDisplayCompositor',
  ...(process.env.WAYLAND_DISPLAY ? ['--ozone-platform=wayland'] : []),
];

const launchOptions = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE
  ? { executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE, args: chromiumArgs }
  : { args: chromiumArgs };

export default defineConfig({
  testDir: '.',
  fullyParallel: false,
  workers: 1,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 1 : 0,
  timeout: 60_000,
  reporter: [['list']],
  use: {
    // A developer's own locale never changes a test's result (specs/Localization.md § Tests).
    locale: 'en-US',
    ...devices['Desktop Chrome'],
    browserName: 'chromium',
    headless: true,
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
    launchOptions,
  },
  projects: [
    {
      name: 'cred-mock',
      testMatch: '**/*.spec.ts',
    },
  ],
});
