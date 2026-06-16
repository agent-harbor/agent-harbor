/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// Early validation of the Nix-provided Chromium browser.
// On NixOS, the Nix Chromium is the ONLY working option (Playwright's bundled
// binaries won't work due to dynamic linker differences). On macOS, the Nix
// Chromium may crash with SIGBUS if the revision is mismatched.
// We validate early and fail with a clear message rather than letting every
// test fail with cryptic "Page crashed" errors.
(function validateBrowserSetup() {
  const exe = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE;
  if (!exe) return; // No Nix Chromium configured, Playwright will use its own

  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const { execSync } = require('child_process');
    execSync(
      `"${exe}" --headless --disable-gpu --no-sandbox --screenshot=/dev/null "data:text/html,<h1>ok</h1>"`,
      { timeout: 15000, stdio: 'pipe' },
    );
  } catch (e: any) {
    const signal = e.signal || '';
    const isSigbus =
      signal === 'SIGBUS' || (e.stderr && e.stderr.toString().includes('BUS_ADRALN'));
    if (isSigbus) {
      console.error(`
╔══════════════════════════════════════════════════════════════════════╗
║  ❌ Nix Chromium SIGBUS crash detected                             ║
╠══════════════════════════════════════════════════════════════════════╣
║                                                                      ║
║  The Nix-provided Chromium at:                                       ║
║  ${exe.slice(0, 66)}
║                                                                      ║
║  crashes with SIGBUS (Bus Error) on this platform.                   ║
║  This is typically caused by a Chromium revision mismatch.           ║
║                                                                      ║
║  To fix:                                                             ║
║  1. Run: nix flake update                                           ║
║  2. Run: just sync-playwright-install                                ║
║  3. Ensure @playwright/test version matches nix playwright-driver    ║
║                                                                      ║
║  Current Nix Playwright version: ${process.env.PLAYWRIGHT_NIX_VERSION || 'unknown'}
║  Browser revision: chromium-${process.env.PLAYWRIGHT_CHROMIUM_REVISION || 'unknown'}
║                                                                      ║
║  For details: specs/Research/Using-Playwright-with-Nix.md            ║
╚══════════════════════════════════════════════════════════════════════╝
`);
      process.exit(1);
    }
    // Non-SIGBUS failure — might be a transient issue, let Playwright try
    console.warn(`⚠️  Nix Chromium smoke test failed (${signal || 'unknown'}), proceeding anyway`);
  }
})();

import { defineConfig, devices } from '@playwright/test';

/**
 * @see https://playwright.dev/docs/test-configuration
 */

// Shared Chromium args for CI and Wayland environments
const chromiumArgs = [
  // macOS 26 Tahoe: Chromium crashes with EXC_BAD_ACCESS in ImageIO when
  // processing Google Fonts loaded via CSS @import. Disabling remote fonts
  // prevents the crash. E2E tests don't need custom fonts for correctness.
  ...(process.platform === 'darwin' ? ['--disable-remote-fonts'] : []),
  // Disable sandbox for CI environments (required for Nix chromium in containerized runners)
  ...(process.env.CI
    ? [
        '--no-sandbox',
        '--disable-setuid-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        // Chrome 143+ zygote process fails in NixOS CI - disable it
        '--no-zygote',
        '--disable-features=VizDisplayCompositor',
      ]
    : []),
  // Wayland support
  ...(process.env.WAYLAND_DISPLAY ? ['--ozone-platform=wayland'] : []),
];

// On macOS 26+ (Tahoe), Chromium crashes with SIGBUS on complex pages.
// start-servers.sh sets PLAYWRIGHT_USE_FIREFOX=1 when this is detected.
const useFirefox = process.env.PLAYWRIGHT_USE_FIREFOX === '1';
if (useFirefox) {
  console.log('ℹ️  Config: using Firefox (Chromium crashes on this platform)');
}

// Device configuration: Desktop Chrome by default, Desktop Firefox on macOS
const desktopDevice = useFirefox ? devices['Desktop Firefox'] : devices['Desktop Chrome'];
const desktopBrowserName = useFirefox ? ('firefox' as const) : ('chromium' as const);

// Browser launch options
const nixBrowserLaunchOptions = useFirefox
  ? {
      launchOptions: {
        executablePath: process.env.PLAYWRIGHT_FIREFOX_EXECUTABLE,
      },
    }
  : process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE
    ? {
        launchOptions: {
          executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,
          args: chromiumArgs,
        },
      }
    : {};

export default defineConfig({
  testDir: '.',
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 2 : 0,
  workers: process.env.CI ? 1 : 2,
  reporter: [['./reporters/minimal-reporter'], ['junit', { outputFile: 'results.xml' }]],
  use: {
    baseURL: process.env.BASE_URL || 'http://localhost:3002',
    trace: 'on',
    headless: process.env.PLAYWRIGHT_HEADLESS !== 'false',
    screenshot: 'only-on-failure',
    video: 'off',
    launchOptions: {
      args: chromiumArgs,
    },
  },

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
      fullyParallel: false,
      use: {
        browserName: desktopBrowserName,
        ...desktopDevice,
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        ...nixBrowserLaunchOptions,
      },
      testMatch: [
        '**/layout-navigation.spec.ts',
        '**/accessibility.spec.ts',
        '**/localstorage-persistence.spec.ts',
        '**/draft-debug.spec.ts',
        '**/simple-test.spec.ts',
        '**/tomselect-debug.spec.ts',
        '**/fixed-height-cards.spec.ts',
        '**/mock-api-example.spec.ts',
        '**/complete-rest-m1-task-details.spec.ts',
        '**/complete-rest-m5-conversation-export-downloads.spec.ts',
        '**/complete-rest-m9-task-details-snapshot-diff.spec.ts',
        '**/complete-rest-m10-session-forking.spec.ts',
        '**/complete-rest-m11-binary-file-preview.spec.ts',
        '**/complete-rest-m12-time-travel-and-branch.spec.ts',
        '**/complete-rest-m13-open-ide-modes.spec.ts',
        '**/complete-rest-m17-custom-form-feedback.spec.ts',
        '**/share-task.spec.ts',
        '**/spec-suggestions.spec.ts',
        '**/scheduled-tasks-dashboard.spec.ts',
        // M17: WebUI /auth/device verification view, driven with a WebAuthn
        // virtual authenticator (CDP) + a stateful device-grant mock.
        '**/device-verification.spec.ts',
        // Carries one @accessibility-tagged test:
        //   "should show save status with proper ARIA attributes" —
        //   verifies role="status" + aria-live="polite" on the save
        //   indicator. The beforeEach now seeds a single draft via
        //   MockServerClient so the draft-task-card mounts.
        '**/draft-save-status.spec.ts',
        // NOT YET WIRED — toast-visual.spec.ts and
        // tom-select-components.spec.ts each carry @accessibility-tagged
        // tests too, and the mock seeding to mount the relevant card is
        // already in place in each spec. Wiring them in surfaces deeper
        // issues that need their own fixes first:
        //
        // toast-visual.spec.ts — clicking Stop on a task-card silently
        //   bails out of stopSession() because
        //   contexts/SessionContext.tsx checks `if (!store()) return;`
        //   and the LiveStore signal is still `undefined` when the
        //   test click lands (getLiveStore() is awaited in onMount).
        //   The test never sees a fetch fire — neither success nor
        //   error — so the page.route() 500 interception never gets
        //   exercised and no toast appears. Fix: gate the button on
        //   store readiness, or surface a toast for the no-store case.
        //
        // tom-select-components.spec.ts — the Accessibility describe
        //   block reveals a real a11y gap: the
        //   <div data-testid="repo-selector"> wrapper has no role,
        //   aria-haspopup, or aria-expanded — TOM Select renders those
        //   on a child node, not the [data-testid] anchor. Fix: either
        //   move data-testid onto the .ts-control / .ts-wrapper that
        //   TOM Select annotates, or proxy the ARIA attrs onto the
        //   wrapper. The @accessibility tags stay on the tests in the
        //   spec file so re-adding the glob here is the only thing
        //   needed after the underlying fix lands.
      ],
    },
    {
      name: 'admin-tests',
      fullyParallel: false,
      use: {
        browserName: desktopBrowserName,
        ...desktopDevice,
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        ...nixBrowserLaunchOptions,
      },
      testMatch: ['**/admin/**/*.spec.ts'],
    },
    {
      name: 'visual-regression-tests',
      fullyParallel: false,
      use: {
        browserName: desktopBrowserName,
        ...desktopDevice,
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        ...nixBrowserLaunchOptions,
      },
      testMatch: '**/visual-regression.spec.ts',
    },
    {
      name: 'performance-tests',
      use: {
        browserName: desktopBrowserName,
        ...desktopDevice,
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        ...nixBrowserLaunchOptions,
      },
      testMatch: '**/performance-tests.spec.ts',
    },
  ],
});
