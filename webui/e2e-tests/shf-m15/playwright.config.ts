/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Standalone Playwright config for Self-Hosted-Fleet **M15**'s browser tests
 * (`just test-shf-m15-webui-e2e`).
 *
 * No mock server and no dev server: each spec starts the real `ah` binaries
 * it needs (`shf-m14/fleet-harness.ts`, shared with M14) — an `ah server start` hub, an
 * `ah server enrollment-agent` executor enrolled through `ah login --bootstrap-token-file`,
 * a workstation `ah daemon serve` — and drives the WebUI the daemon serves
 * from the CSR build (`AH_WEBUI_DIR`), exactly as `ah webui` serves it.
 * Shaped after `tpwi-m22/playwright.config.ts`, including the
 * Nix-provided-Chromium handling.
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
      name: 'shf-m15-browser',
      testMatch: '**/*.spec.ts',
    },
  ],
});
