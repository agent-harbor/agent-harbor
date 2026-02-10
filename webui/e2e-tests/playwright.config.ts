/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { defineConfig, devices } from '@playwright/test';

/**
 * @see https://playwright.dev/docs/test-configuration
 *
 * NOTE: Nix browsers currently have version mismatch issues (chromium-1181 vs chromium-1200).
 * Playwright will use locally installed browsers until Nix flake is updated.
 */
export default defineConfig({
  testDir: './tests',
  /* Run tests in files in parallel */
  fullyParallel: true,
  /* Fail the build on CI if you accidentally left test.only in the source code. */
  forbidOnly: !!process.env.CI,
  /* Retry on CI only */
  retries: process.env.CI ? 2 : 0,
  /* Limit parallelism to avoid mock server contention */
  workers: process.env.CI ? 1 : 2,
  /* Reporter to use. See https://playwright.dev/docs/test-reporters */
  reporter: [
    ['./reporters/minimal-reporter'], // Custom minimal reporter following AGENTS.md guidelines
    ['junit', { outputFile: 'results.xml' }], // Keep JUnit for CI/CD integration
  ],
  /* Shared settings for all the projects below. See https://playwright.dev/docs/api/class-testoptions. */
  use: {
    /* Base URL to use in actions like `await page.goto('/')`. */
    baseURL: process.env.BASE_URL || 'http://localhost:3002',

    /* Collect trace when retrying the failed test. See https://playwright.dev/docs/trace-viewer */
    trace: 'on',

    /* Run tests in headless mode to prevent browser windows from opening
     * Can be overridden via PLAYWRIGHT_HEADLESS=false for debugging */
    headless: process.env.PLAYWRIGHT_HEADLESS !== 'false',

    /* Capture all browser activity to log files per AGENTS.md guidelines */
    screenshot: 'only-on-failure',
    video: 'off',

    /* Wayland support: Enable Ozone platform for Chromium when running under Wayland
     * The WAYLAND_DISPLAY environment variable is automatically set by wayland-run-test.sh
     * This configuration is ignored when running under X11 (DISPLAY) */
    launchOptions: {
      args: [
        // Disable sandbox for CI environments (required for Nix chromium in containerized runners)
        ...(process.env.CI ? ['--no-sandbox', '--disable-setuid-sandbox'] : []),
        // Wayland support
        ...(process.env.WAYLAND_DISPLAY ? ['--ozone-platform=wayland'] : []),
      ],
    },
  },

  /* Configure projects for different test types */
  projects: [
    {
      name: 'api-tests',
      testMatch: '**/api-contract.spec.ts',
      use: {
        baseURL: process.env.API_BASE_URL || 'http://localhost:3001',
      },
    },
    {
      name: 'build-tooling-tests',
      testMatch: '**/build-tooling.spec.ts',
      use: {
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
      },
    },
    {
      name: 'infrastructure-tests',
      testMatch: '**/example.spec.ts',
      use: {
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
      },
    },
    {
      name: 'browser-tests',
      // Reduce parallelism for browser tests that use mock server to avoid contention
      fullyParallel: false,
      use: {
        browserName: 'chromium',
        ...devices['Desktop Chrome'],
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        // Use Nix-provided chromium executable for consistent behavior across environments
        // The Nix flake sets PLAYWRIGHT_CHROMIUM_EXECUTABLE to point to the chrome binary
        ...(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE
          ? {
              launchOptions: {
                executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,
                args: [
                  // Disable sandbox for CI environments (required for Nix chromium in containerized runners)
                  ...(process.env.CI ? ['--no-sandbox', '--disable-setuid-sandbox'] : []),
                  // Wayland support
                  ...(process.env.WAYLAND_DISPLAY ? ['--ozone-platform=wayland'] : []),
                ],
              },
            }
          : {}),
      },
      testMatch: [
        '**/layout-navigation.spec.ts',
        '**/accessibility.spec.ts',
        '**/localstorage-persistence.spec.ts',
        '**/draft-debug.spec.ts',
        '**/session-interactions.spec.ts',
        '**/session-management.spec.ts',
        '**/task-creation.spec.ts',
        '**/task-creation-flow.spec.ts',
        '**/tom-select-customization.spec.ts',
        '**/critical-bugs.spec.ts',
        '**/sse-debug.spec.ts',
        '**/tom-select-direction.spec.ts',
        '**/tomselect-debug.spec.ts',
        '**/fixed-height-cards.spec.ts',
        '**/draft-keyboard-navigation.spec.ts',
        '**/focus-management.spec.ts',
        '**/focus-blur-scrolling.spec.ts',
        '**/reporter-validation.spec.ts',
        '**/simple-test.spec.ts',
        '**/tom-select-upward-positioning.spec.ts',
        '**/mock-api-example.spec.ts',
      ],
    },
    {
      name: 'admin-tests',
      // Admin tests run serially to avoid state conflicts
      fullyParallel: false,
      use: {
        browserName: 'chromium',
        ...devices['Desktop Chrome'],
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        // Use Nix-provided chromium executable for consistent behavior across environments
        ...(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE
          ? {
              launchOptions: {
                executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,
                args: [
                  // Disable sandbox for CI environments (required for Nix chromium in containerized runners)
                  ...(process.env.CI ? ['--no-sandbox', '--disable-setuid-sandbox'] : []),
                  // Wayland support
                  ...(process.env.WAYLAND_DISPLAY ? ['--ozone-platform=wayland'] : []),
                ],
              },
            }
          : {}),
      },
      testMatch: [
        '**/admin/e2e_admin_creates_tenant.spec.ts',
        '**/admin/e2e_quota_update_reflects_immediately.spec.ts',
        '**/admin/e2e_api_key_rotation.spec.ts',
      ],
    },
    {
      name: 'visual-regression-tests',
      use: {
        browserName: 'chromium',
        ...devices['Desktop Chrome'],
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        // Force use of Nix browser for consistent rendering
        ...(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE
          ? {
              launchOptions: {
                executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,
                args: [
                  // Disable sandbox for CI environments (required for Nix chromium in containerized runners)
                  ...(process.env.CI ? ['--no-sandbox', '--disable-setuid-sandbox'] : []),
                  // Wayland support
                  ...(process.env.WAYLAND_DISPLAY ? ['--ozone-platform=wayland'] : []),
                ],
              },
            }
          : {}),
        // Visual regression specific settings
        screenshot: 'on', // Capture screenshots for all tests
        video: 'off', // No video for snapshot tests
      },
      testMatch: '**/visual-regression.spec.ts',
      // Visual regression tests with mock data run sequentially to reduce
      // mock server contention from parallel browser workers.
      fullyParallel: false,
      // Snapshot tolerance for minor rendering differences across platforms
      expect: {
        toMatchSnapshot: {
          maxDiffPixels: 500, // Allow minor rendering differences from CSS animation timing, cursor blink, font hinting
        },
      },
    },
    {
      name: 'performance-tests',
      use: {
        browserName: 'chromium',
        ...devices['Desktop Chrome'],
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        // Force use of Nix browser for consistent performance metrics
        ...(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE
          ? {
              launchOptions: {
                executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,
                args: [
                  // Disable sandbox for CI environments (required for Nix chromium in containerized runners)
                  ...(process.env.CI ? ['--no-sandbox', '--disable-setuid-sandbox'] : []),
                  // Wayland support
                  ...(process.env.WAYLAND_DISPLAY ? ['--ozone-platform=wayland'] : []),
                ],
              },
            }
          : {}),
        // Performance testing specific settings
        screenshot: 'only-on-failure',
        video: 'off',
      },
      testMatch: '**/performance-tests.spec.ts',
      // Performance tests should run in isolation for accurate measurements
      fullyParallel: false,
    },
  ],

  /* Note: Servers are started via start-servers.sh script for reliable orchestration */
});
