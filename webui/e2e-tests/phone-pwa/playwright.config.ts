/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Standalone Playwright config for the phone PWA tests (specs/Phone-PWA.md,
 * plan milestones/2026-11-27-Agent-Harbor-Phone.milestones.org). Run from
 * webui/e2e-tests, after `cargo build -p ah-cli --bin ah` and the CSR build
 * (`just webui-build-csr`), as `just test-phone-pwa-e2e` does:
 *
 *   AH_BIN=<target>/debug/ah AH_WEBUI_DIR=<repo>/webui/app/dist/client \
 *     node ../../node_modules/playwright/cli.js test --config=phone-pwa/playwright.config.ts
 *
 * No mock server and no dev server: each spec starts a real `ah server start`
 * hub of its own (`../shf-m14/fleet-harness.ts`, isolated `AH_HOME`, loopback
 * ports) and drives the WebUI it serves from the CSR build, with the hub's own
 * headers. A loopback origin is a secure context, so the service worker
 * registers over plain HTTP.
 *
 * Two phones are emulated: Chromium as a Pixel 7 (Android Chrome) and WebKit
 * as an iPhone 13 (iOS Safari). Emulation covers the layout, touch and the
 * engine; what only a real phone shows (installing, the vendor push path,
 * audio with the screen locked) is PHN-M6's.
 */

import { defineConfig, devices } from '@playwright/test';

const chromiumArgs = [
  '--no-sandbox',
  '--disable-setuid-sandbox',
  '--disable-gpu',
  '--disable-dev-shm-usage',
  // Chrome 143+ zygote process fails in NixOS CI — disable it.
  '--no-zygote',
  ...(process.env.WAYLAND_DISPLAY ? ['--ozone-platform=wayland'] : []),
];

const chromiumLaunch = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE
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
    headless: true,
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },
  projects: [
    {
      name: 'phone-android',
      testMatch: '**/*.spec.ts',
      use: { ...devices['Pixel 7'], browserName: 'chromium', launchOptions: chromiumLaunch },
    },
    {
      name: 'phone-ios',
      testMatch: '**/*.spec.ts',
      use: { ...devices['iPhone 13'], browserName: 'webkit' },
    },
  ],
});
