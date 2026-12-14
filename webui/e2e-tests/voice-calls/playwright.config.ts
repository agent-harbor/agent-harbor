/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Standalone Playwright config for the WebUI's calls against a real hub and a
 * real call engine (`just test-voice-calls-e2e`; milestones/2026-11-27-Voice-
 * Calls-In-Product.milestones.org, VCP-M1d).
 *
 * No mock server and no dev server: each spec starts the voice prototypes'
 * conductor as the call engine (`conductor.ts`) and an `ah server start` hub
 * pointed at it (`../shf-m14/fleet-harness.ts`), and drives the WebUI the hub
 * serves (`AH_WEBUI_DIR`).
 *
 * The microphone is Chromium's fake capture device (a synthetic tone), granted
 * without a prompt, and the page's audio output is muted: an automated run
 * never opens a real microphone and never plays sound.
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
  // https://developer.chrome.com/docs/web-platform/webrtc-testing
  '--use-fake-ui-for-media-stream',
  '--use-fake-device-for-media-stream',
  '--mute-audio',
  // The ring tone starts with no click (WCALL-AREQ2's tone, muted above), so a
  // test can see which tab plays it.
  '--autoplay-policy=no-user-gesture-required',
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
  // A cold hub start runs every migration, the conductor starts its Python,
  // and the host may be loaded.
  timeout: 900_000,
  expect: { timeout: 60_000 },
  reporter: [['list']],
  use: {
    // A developer's own locale never changes a test's result (specs/Localization.md § Tests).
    locale: 'en-US',
    ...devices['Desktop Chrome'],
    browserName: 'chromium',
    headless: true,
    permissions: ['microphone'],
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
    launchOptions,
  },
  projects: [
    {
      name: 'voice-calls-browser',
      testMatch: '**/*.spec.ts',
    },
  ],
});
