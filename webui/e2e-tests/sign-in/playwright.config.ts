/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Standalone Playwright config for the hub sign-in browser tests
 * (specs/WebUI-PRD.md, WSIGN-AREQ1 and WSIGN-AREQ2). Run from webui/e2e-tests,
 * after `cargo build -p ah-cli --bin ah` and the CSR build, as
 * `test-webui-term-e2e` runs its own:
 *
 *   AH_BIN=<target>/debug/ah AH_WEBUI_DIR=<repo>/webui/app/dist/client \
 *     ../../scripts/xvfb-run-test.sh node ../../node_modules/playwright/cli.js \
 *     test --config=sign-in/playwright.config.ts
 *
 * No mock server and no dev server: each spec starts a real `ah server start`
 * hub of its own (`../shf-m14/fleet-harness.ts`), with an isolated `AH_HOME`,
 * an API key (so REST authentication, and with it the sign-in gate, is on) and
 * a password set by `ah server set-password`, and drives the WebUI that hub
 * serves from the CSR build (`AH_WEBUI_DIR`). No fleet hub is touched. Shaped
 * after `webui-term/playwright.config.ts`, including the Nix-provided-Chromium
 * handling.
 */

import { defineConfig, devices } from '@playwright/test';

import { UNTRUSTWORTHY_HUB_NAME } from './untrustworthy-origin';

const chromiumArgs = [
  `--host-resolver-rules=MAP ${UNTRUSTWORTHY_HUB_NAME} 127.0.0.1`,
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
  timeout: 600_000,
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
      name: 'webui-sign-in-browser',
      testMatch: '**/*.spec.ts',
    },
  ],
});
