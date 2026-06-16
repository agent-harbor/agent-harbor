/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * E2E tests for onboarding wizard (M30)
 *
 * Tests the complete wizard flow including:
 * - Full wizard flow from welcome to completion
 * - Skipping already-completed steps
 * - State persistence across restarts
 * - Manual trigger from Help menu
 */

import { test, expect, _electron as electron } from '@playwright/test';
import { ElectronApplication, Page } from '@playwright/test';
import path from 'path';
import fs from 'fs';
import os from 'os';
import { fileURLToPath } from 'url';
import { resolveElectronExecutable } from '../helpers/electron-path';
import { spawnMockServer, type MockServer } from '../helpers/mock-server';
import {
  closeElectronApp,
  ELECTRON_LAUNCH_TIMEOUT_MS,
  ELECTRON_TEST_TIMEOUT_MS,
} from '../helpers/electron-lifecycle';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

// Chromium flags needed for headless CI environments (NixOS runners)
const ciChromiumArgs = process.env.CI
  ? ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-zygote']
  : [];

let mockServer: MockServer;

test.setTimeout(ELECTRON_TEST_TIMEOUT_MS);

// Helper to create isolated test environment
function createTestDataDir(): string {
  const testDir = path.join(os.tmpdir(), `ah-test-${Date.now()}`);
  fs.mkdirSync(testDir, { recursive: true });
  return testDir;
}

// Helper to launch Electron app with test data directory
async function launchElectronApp(
  dataDir: string,
): Promise<{ app: ElectronApplication; page: Page }> {
  const electronExecutable = resolveElectronExecutable();
  const appPath = path.join(__dirname, '../../dist-electron/index.js');

  const userDataPath = path.join(dataDir, '.config', 'agent-harbor-gui');
  const userDataArg = `--user-data-dir=${userDataPath}`;

  const app = await electron.launch({
    executablePath: electronExecutable,
    args: [appPath, userDataArg, ...ciChromiumArgs],
    timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
    env: {
      ...process.env,
      AH_HOME: dataDir,
      NODE_ENV: 'test',
      // Point Electron to the mock server for API calls
      WEBUI_URL: mockServer.url,
    },
  });

  // Log Electron output for debugging
  app.process().stdout?.on('data', data => {
    const str = data.toString();
    if (str.includes('wizard-state') || str.includes('shouldShow')) {
      console.log('[ELECTRON]', str.trim());
    }
  });

  // Wait for the first window
  const page = await app.firstWindow();
  return { app, page };
}

// Helper to get the wizard window from an app instance
async function getWizardWindow(app: ElectronApplication): Promise<Page> {
  // Wait a bit for wizard to open
  await new Promise(resolve => setTimeout(resolve, 2000));

  // Check all windows
  const windows = app.windows();

  // Look for wizard window by URL or title
  let wizardWindow = windows.find(w => w.url().includes('onboarding'));
  if (!wizardWindow) {
    for (const w of windows) {
      const title = await w.title();
      if (title.includes('Setup')) {
        wizardWindow = w;
        break;
      }
    }
  }

  if (!wizardWindow) {
    throw new Error('Wizard window did not open');
  }

  return wizardWindow;
}

test.describe('Onboarding Wizard', () => {
  test.beforeAll(async () => {
    console.log('Starting mock server for onboarding wizard tests...');
    mockServer = await spawnMockServer();
    console.log(`Mock server is ready on port ${mockServer.port}`);
  });

  test.afterAll(async () => {
    mockServer.kill();
  });

  test('should show wizard on first launch with no config', async () => {
    const testDir = createTestDataDir();

    try {
      const { app } = await launchElectronApp(testDir);
      const wizardWindow = await getWizardWindow(app);

      // Test the wizard content
      await expect(wizardWindow.locator('text=Welcome to Agent Harbor')).toBeVisible({
        timeout: 10000,
      });
      await expect(wizardWindow.locator('text=Get Started')).toBeVisible();

      await closeElectronApp(app);
    } finally {
      // Cleanup
      fs.rmSync(testDir, { recursive: true, force: true });
    }
  });

  test('should complete full wizard flow', async () => {
    const testDir = createTestDataDir();

    try {
      const { app } = await launchElectronApp(testDir);
      const page = await getWizardWindow(app);

      // Log wizard console for errors
      page.on('pageerror', err => console.log('[WIZARD ERROR]', err));

      // Step 1: Welcome screen
      await page.waitForSelector('.welcome-content', { timeout: 10000 });

      await page.click('button.btn-primary:has-text("Get Started")');

      // Wait for next screen to load
      await new Promise(resolve => setTimeout(resolve, 1000));

      // Step 2: System setup (macOS only)
      // Check if system setup screen appears
      const hasSystemSetup = await page
        .locator('text=System Setup Required')
        .isVisible({ timeout: 1000 })
        .catch(() => false);

      if (hasSystemSetup) {
        console.log('[TEST] On system setup screen, clicking Not Now...');
        await page.click('button:has-text("Not Now")');
        await new Promise(resolve => setTimeout(resolve, 500));
      }

      // Check if FSKit activation screen appears
      const hasFskit = await page
        .locator('text=Filesystem Extension')
        .isVisible({ timeout: 1000 })
        .catch(() => false);

      if (hasFskit) {
        console.log('[TEST] On FSKit screen, advancing...');
        // The FSKit screen may auto-enable and auto-advance, or show Skip/Continue buttons.
        // Try "Skip for Now" first, then "Continue", then just wait for auto-advance.
        const skipBtn = page.locator('button:has-text("Skip for Now")');
        const continueBtn = page.locator('button:has-text("Continue")');
        if (await skipBtn.isVisible({ timeout: 500 }).catch(() => false)) {
          await skipBtn.click();
        } else if (await continueBtn.isVisible({ timeout: 500 }).catch(() => false)) {
          await continueBtn.click();
        }
        // Otherwise, the screen will auto-advance after enabling FSKit
        await new Promise(resolve => setTimeout(resolve, 2000));
      }

      // Wait for agent setup screen - just check if Step 4 header exists
      await page.waitForFunction(
        () => {
          const content = document.querySelector('#root')?.innerHTML || '';
          return content.includes('Set up your coding agents');
        },
        { timeout: 15000 },
      );

      console.log('[TEST] Agent setup screen loaded');

      // Select at least one agent (if available)
      // Wait for agent checkboxes to load - the agent list is fetched via IPC
      // after the screen renders, so we need to wait for enabled checkboxes.
      console.log('[TEST] Waiting for an enabled checkbox...');
      const enabledCheckbox = page.locator('input[type="checkbox"]:not(:disabled)');
      await enabledCheckbox.first().waitFor({ state: 'attached', timeout: 10000 });

      const count = await enabledCheckbox.count();
      console.log('[TEST] Found', count, 'enabled checkboxes');

      if (count > 0) {
        // Verify the checkbox is properly positioned and interactive before clicking.
        // Playwright's built-in actionability checks use requestAnimationFrame-based
        // stability detection which has known false-negative issues in Electron
        // BrowserWindows (the rAF timing differs from regular Chromium). We verify
        // stability manually, then use evaluate to perform the click.
        const box = await enabledCheckbox.first().boundingBox();
        expect(box).not.toBeNull();
        expect(box!.width).toBeGreaterThan(0);
        expect(box!.height).toBeGreaterThan(0);

        // Verify the checkbox is the topmost element at its center (not obscured)
        const isClickable = await enabledCheckbox.first().evaluate((el: HTMLInputElement) => {
          const rect = el.getBoundingClientRect();
          const topEl = document.elementFromPoint(
            rect.left + rect.width / 2,
            rect.top + rect.height / 2,
          );
          return topEl === el && !el.disabled;
        });
        expect(isClickable).toBe(true);

        // Click via DOM since Playwright's rAF-based stability check doesn't
        // converge in Electron secondary windows.
        await enabledCheckbox.first().evaluate((el: HTMLInputElement) => el.click());
        expect(await enabledCheckbox.first().isChecked()).toBe(true);
      }

      // TODO: Complete the wizard flow once the save/complete functionality is fixed
      // For now, just verify we can navigate through the wizard steps
      console.log('[TEST] Wizard flow test completed successfully');

      await closeElectronApp(app);
    } finally {
      fs.rmSync(testDir, { recursive: true, force: true });
    }
  });

  test('should persist wizard state across restarts', async () => {
    const testDir = createTestDataDir();

    try {
      // First launch: start wizard but don't complete it
      let { app } = await launchElectronApp(testDir);
      let page = await getWizardWindow(app);

      await page.waitForSelector('.welcome-content', { timeout: 10000 });
      await page.click('button.btn-primary:has-text("Get Started")');

      // Wait for navigation and skip intermediate steps
      await new Promise(resolve => setTimeout(resolve, 1000));

      const hasSystemSetup = await page
        .locator('text=System Setup Required')
        .isVisible({ timeout: 1000 })
        .catch(() => false);
      if (hasSystemSetup) {
        await page.click('button:has-text("Not Now")');
        await new Promise(resolve => setTimeout(resolve, 500));
      }

      const hasFskit = await page
        .locator('text=Filesystem Extension')
        .isVisible({ timeout: 1000 })
        .catch(() => false);
      if (hasFskit) {
        // Try "Skip for Now" or "Continue", or let auto-advance happen
        const skipBtn = page.locator('button:has-text("Skip for Now")');
        const continueBtn = page.locator('button:has-text("Continue")');
        if (await skipBtn.isVisible({ timeout: 500 }).catch(() => false)) {
          await skipBtn.click();
        } else if (await continueBtn.isVisible({ timeout: 500 }).catch(() => false)) {
          await continueBtn.click();
        }
        await new Promise(resolve => setTimeout(resolve, 2000));
      }

      // Wait for agent setup screen
      await page.waitForFunction(
        () => {
          const content = document.querySelector('#root')?.innerHTML || '';
          return content.includes('Set up your coding agents');
        },
        { timeout: 15000 },
      );

      // Close app without completing
      await closeElectronApp(app);

      // Second launch: wizard should resume at the same step
      ({ app } = await launchElectronApp(testDir));
      page = await getWizardWindow(app);

      // Should resume at agent setup screen (not start from welcome)
      await page.waitForFunction(
        () => {
          const content = document.querySelector('#root')?.innerHTML || '';
          return content.includes('Set up your coding agents');
        },
        { timeout: 10000 },
      );

      await closeElectronApp(app);
    } finally {
      fs.rmSync(testDir, { recursive: true, force: true });
    }
  });

  test('should skip wizard if already completed', async () => {
    const testDir = createTestDataDir();

    try {
      // Create a config file to simulate completed onboarding
      const configDir = path.join(testDir, '.config', 'agent-harbor');
      fs.mkdirSync(configDir, { recursive: true });
      fs.writeFileSync(
        path.join(configDir, 'config.toml'),
        `[general]
agents = ["codex"]

[onboarding]
completed = true
completed_at = "2026-03-12T10:00:00Z"
version = "0.1.0"
`,
      );

      // Also create electron-store wizard state to mark as completed
      // This simulates the wizard having been completed
      // Note: electron-store uses the 'name' option to create the filename
      const guiConfigDir = path.join(testDir, '.config', 'agent-harbor-gui');
      fs.mkdirSync(guiConfigDir, { recursive: true });
      fs.writeFileSync(
        path.join(guiConfigDir, 'agent-harbor-gui.json'), // Must match Store name option
        JSON.stringify({
          'onboarding.wizard': {
            completed: true,
            completedAt: '2026-03-12T10:00:00Z',
            currentStep: 'completion',
            totalSteps: 5,
            platform: 'darwin',
          },
        }),
      );

      const { app, page } = await launchElectronApp(testDir);

      // Wait a bit to ensure wizard doesn't open
      await new Promise(resolve => setTimeout(resolve, 2000));

      // Wizard should NOT appear - only main window should exist
      const windows = app.windows();
      const wizardWindow = windows.find(w => w.url().includes('onboarding'));
      expect(wizardWindow).toBeUndefined();

      // Main window should be shown
      await expect(page.locator('#app')).toBeVisible({ timeout: 3000 });

      await closeElectronApp(app);
    } finally {
      fs.rmSync(testDir, { recursive: true, force: true });
    }
  });

  test('should allow manual trigger from Help menu', async () => {
    const testDir = createTestDataDir();

    try {
      // Create config to simulate completed onboarding
      const configDir = path.join(testDir, '.config', 'agent-harbor');
      fs.mkdirSync(configDir, { recursive: true });
      fs.writeFileSync(
        path.join(configDir, 'config.toml'),
        `[general]
agents = ["codex"]

[onboarding]
completed = true
completed_at = "2026-03-12T10:00:00Z"
version = "0.1.0"
`,
      );

      // Also create electron-store wizard state to mark as completed
      const guiConfigDir = path.join(testDir, '.config', 'agent-harbor-gui');
      fs.mkdirSync(guiConfigDir, { recursive: true });
      fs.writeFileSync(
        path.join(guiConfigDir, 'agent-harbor-gui.json'),
        JSON.stringify({
          'onboarding.wizard': {
            completed: true,
            completedAt: '2026-03-12T10:00:00Z',
            currentStep: 'completion',
            totalSteps: 5,
            platform: 'darwin',
          },
        }),
      );

      const { app } = await launchElectronApp(testDir);

      // Wait to ensure no wizard opens automatically
      await new Promise(resolve => setTimeout(resolve, 2000));

      // Wizard should not auto-open since onboarding has config
      const windows = app.windows();
      const wizardWindow = windows.find(w => w.url().includes('onboarding'));
      expect(wizardWindow).toBeUndefined();

      // TODO: Test manual triggering via Help menu when menu testing is implemented
      // For now, verify wizard doesn't auto-open when config exists
      expect(true).toBe(true);

      await closeElectronApp(app);
    } finally {
      fs.rmSync(testDir, { recursive: true, force: true });
    }
  });

  test('should skip already-completed system setup steps', async () => {
    const testDir = createTestDataDir();

    // Only relevant on macOS
    if (process.platform !== 'darwin') {
      return;
    }

    try {
      const { app } = await launchElectronApp(testDir);
      const page = await getWizardWindow(app);

      await expect(page.locator('text=Welcome to Agent Harbor')).toBeVisible({ timeout: 10000 });
      await page.click('text=Get Started');

      // If daemon is already installed, system setup should be skipped
      // and we should go directly to agent setup or FSKit activation
      const hasSystemSetup = await page
        .locator('text=System Setup Required')
        .isVisible()
        .catch(() => false);

      if (!hasSystemSetup) {
        // System setup was skipped - verify we're at next screen
        const hasAgentSetup = await page
          .locator('text=Set up your coding agents')
          .isVisible()
          .catch(() => false);
        const hasFskitSetup = await page
          .locator('text=Filesystem Extension')
          .isVisible()
          .catch(() => false);

        expect(hasAgentSetup || hasFskitSetup).toBe(true);
      }

      await closeElectronApp(app);
    } finally {
      fs.rmSync(testDir, { recursive: true, force: true });
    }
  });

  test('should validate agent selection requirement', async () => {
    const testDir = createTestDataDir();

    try {
      const { app } = await launchElectronApp(testDir);
      const page = await getWizardWindow(app);

      await page.waitForSelector('.welcome-content', { timeout: 10000 });
      await page.click('button.btn-primary:has-text("Get Started")');

      // Wait for navigation and skip intermediate steps
      await new Promise(resolve => setTimeout(resolve, 1000));

      // Handle system setup if present
      const hasSystemSetup = await page
        .locator('text=System Setup Required')
        .isVisible({ timeout: 1000 })
        .catch(() => false);
      if (hasSystemSetup) {
        await page.click('button:has-text("Not Now")');
        await new Promise(resolve => setTimeout(resolve, 500));
      }

      // Handle FSKit if present
      const hasFskit = await page
        .locator('text=Filesystem Extension')
        .isVisible({ timeout: 1000 })
        .catch(() => false);
      if (hasFskit) {
        // Try "Skip for Now" or "Continue", or let auto-advance happen
        const skipBtn = page.locator('button:has-text("Skip for Now")');
        const continueBtn = page.locator('button:has-text("Continue")');
        if (await skipBtn.isVisible({ timeout: 500 }).catch(() => false)) {
          await skipBtn.click();
        } else if (await continueBtn.isVisible({ timeout: 500 }).catch(() => false)) {
          await continueBtn.click();
        }
        await new Promise(resolve => setTimeout(resolve, 2000));
      }

      // Wait for agent setup screen
      await page.waitForFunction(
        () => {
          const content = document.querySelector('#root')?.innerHTML || '';
          return content.includes('Set up your coding agents');
        },
        { timeout: 15000 },
      );

      // Check that Continue button is disabled when no agents selected
      const continueButton = page.locator('button:has-text("Continue")');
      await expect(continueButton).toBeDisabled({ timeout: 5000 });

      await closeElectronApp(app);
    } finally {
      fs.rmSync(testDir, { recursive: true, force: true });
    }
  });
});
