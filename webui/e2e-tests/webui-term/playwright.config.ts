/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Standalone Playwright config for the WebUI terminal bridge browser test
 * (`just test-webui-term-e2e`).
 *
 * No mock server and no dev server: the spec starts a real workstation
 * `ah daemon serve` (`shf-m14/fleet-harness.ts`) with an isolated `AH_HOME`,
 * has it launch a real session, and drives the WebUI the daemon serves from
 * the CSR build (`AH_WEBUI_DIR`), exactly as `ah webui` serves it. Shaped
 * after `shf-m15/playwright.config.ts`, including the Nix-provided-Chromium
 * handling.
 */

import { defineConfig, devices } from '@playwright/test';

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
  retries: 0,
  // A cold hub start runs every migration, and the host may be loaded.
  timeout: 900_000,
  expect: { timeout: 60_000 },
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
      name: 'webui-term-browser',
      testMatch: '**/*.spec.ts',
    },
  ],
});
