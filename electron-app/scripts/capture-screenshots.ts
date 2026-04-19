/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Capture screenshots from the Electron app for visual design review.
 *
 * Usage:
 *   # Build first: just electron-build-dev
 *   npx tsx scripts/capture-screenshots.ts [options]
 *
 * Options:
 *   --size <name>       Capture only this viewport size (wide|desktop|laptop)
 *   --output-dir <dir>  Output directory (default: screenshots/)
 *   --web-only          Skip native window capture (page.screenshot only)
 *   --native-only       Skip web content capture (BrowserWindow.capturePage only)
 *
 * Requires the mock server build and Electron build to be available.
 * Build them with: just electron-build-mock-server && just electron-build-dev
 */

import { _electron as electron } from 'playwright';
import type { ElectronApplication, Page } from 'playwright';
import { existsSync, mkdirSync } from 'fs';
import { resolve, join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { resolveElectronExecutable } from '../tests/helpers/electron-path';
import { spawnMockServer, type MockServer } from '../tests/helpers/mock-server';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

const SIZES: Record<string, { width: number; height: number }> = {
  wide: { width: 1920, height: 1080 },
  desktop: { width: 1280, height: 800 },
  laptop: { width: 1440, height: 900 },
};

// Chromium flags for headless/CI environments
const chromiumArgs = process.env.CI
  ? ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-zygote']
  : [];

interface Options {
  size?: string;
  outputDir: string;
  webOnly: boolean;
  nativeOnly: boolean;
}

function parseArgs(argv: string[]): Options {
  const args = argv.slice(2);
  let size: string | undefined;
  let outputDir = resolve(__dirname, '../screenshots');
  let webOnly = false;
  let nativeOnly = false;

  for (let i = 0; i < args.length; i++) {
    switch (args[i]) {
      case '--size':
        size = args[++i];
        break;
      case '--output-dir':
        outputDir = resolve(args[++i]);
        break;
      case '--web-only':
        webOnly = true;
        break;
      case '--native-only':
        nativeOnly = true;
        break;
      default:
        console.warn(`Unknown argument: ${args[i]}`);
    }
  }

  if (size && !SIZES[size]) {
    console.error(`Unknown size "${size}". Available: ${Object.keys(SIZES).join(', ')}`);
    process.exit(1);
  }

  if (webOnly && nativeOnly) {
    console.error('Cannot specify both --web-only and --native-only');
    process.exit(1);
  }

  return { size, outputDir, webOnly, nativeOnly };
}

/**
 * Capture a screenshot using Electron's native BrowserWindow.capturePage().
 * This captures the entire window content as rendered by the compositor,
 * but does NOT include OS window decorations (title bar is part of the OS, not the app).
 * It does capture any custom title bar rendered within the BrowserWindow.
 */
async function captureNative(electronApp: ElectronApplication, filepath: string): Promise<void> {
  const imageBuffer = await electronApp.evaluate(async ({ BrowserWindow }) => {
    const win = BrowserWindow.getAllWindows()[0];
    if (!win) throw new Error('No BrowserWindow found');
    const image = await win.capturePage();
    return image.toPNG();
  });

  const { writeFileSync } = await import('fs');
  writeFileSync(filepath, Buffer.from(imageBuffer));
}

/**
 * Resize the Electron BrowserWindow to the given dimensions.
 */
async function resizeWindow(
  electronApp: ElectronApplication,
  width: number,
  height: number,
): Promise<void> {
  await electronApp.evaluate(
    async ({ BrowserWindow }, { w, h }) => {
      const win = BrowserWindow.getAllWindows()[0];
      if (!win) throw new Error('No BrowserWindow found');
      win.setSize(w, h);
      // Allow the resize to settle
      await new Promise(r => setTimeout(r, 500));
    },
    { w: width, h: height },
  );
}

async function main(): Promise<void> {
  const opts = parseArgs(process.argv);

  // Verify Electron build exists
  const distElectronPath = join(__dirname, '../dist-electron/index.js');
  if (!existsSync(distElectronPath)) {
    console.error(
      'Electron build not found at dist-electron/index.js.\n' +
        'Build it first with: just electron-build-dev',
    );
    process.exit(1);
  }

  // Resolve Electron executable
  const electronExecutable = resolveElectronExecutable();
  if (!electronExecutable) {
    console.error(
      'Could not find Electron executable.\n' +
        'Set AH_ELECTRON_PATH or install electron in node_modules.',
    );
    process.exit(1);
  }

  // Prepare output directory
  mkdirSync(opts.outputDir, { recursive: true });

  // Determine sizes to capture
  const targetSizes = opts.size ? { [opts.size]: SIZES[opts.size] } : SIZES;

  // Start mock server
  console.log('Starting mock server...');
  let mockServer: MockServer;
  try {
    mockServer = await spawnMockServer();
  } catch (err) {
    console.error(
      'Failed to start mock server.\n' +
        'Build it first with: just electron-build-mock-server\n' +
        `Error: ${err instanceof Error ? err.message : String(err)}`,
    );
    process.exit(1);
  }
  console.log(`Mock server ready on port ${mockServer.port}`);

  // Launch Electron
  console.log('Launching Electron app...');
  let electronApp: ElectronApplication;
  try {
    electronApp = await electron.launch({
      executablePath: electronExecutable,
      args: [...chromiumArgs, distElectronPath],
      timeout: 60000,
      env: {
        ...process.env,
        NODE_ENV: 'test',
        WEBUI_URL: mockServer.url,
      },
    });
  } catch (err) {
    mockServer.kill();
    console.error(
      `Failed to launch Electron app: ${err instanceof Error ? err.message : String(err)}`,
    );
    process.exit(1);
  }

  // Wait for the first window
  const page: Page = await electronApp.firstWindow();
  await page.waitForLoadState('domcontentloaded');

  // Wait for the app content to render
  try {
    await page.waitForSelector('#app', { timeout: 15000 });
  } catch {
    console.warn('Warning: #app selector not found within timeout, proceeding anyway...');
  }

  // Allow hydration and initial rendering to settle
  await page.waitForTimeout(1000);

  let captured = 0;
  const totalCaptures = Object.keys(targetSizes).length * (opts.webOnly || opts.nativeOnly ? 1 : 2);

  console.log(
    `\nCapturing ${totalCaptures} screenshots ` +
      `(${Object.keys(targetSizes).length} sizes` +
      `${!opts.webOnly && !opts.nativeOnly ? ' x 2 modes' : ''})...\n`,
  );

  for (const [sizeName, size] of Object.entries(targetSizes)) {
    console.log(`[${sizeName}] ${size.width}x${size.height}`);

    // Resize the window
    await resizeWindow(electronApp, size.width, size.height);

    // Wait for any layout shifts after resize
    await page.waitForTimeout(500);

    // Web content screenshot (page.screenshot)
    if (!opts.nativeOnly) {
      const webFilename = `dashboard-web-${sizeName}.png`;
      const webFilepath = join(opts.outputDir, webFilename);
      try {
        await page.screenshot({ path: webFilepath, fullPage: false });
        captured++;
        console.log(`  Saved: ${webFilename}`);
      } catch (err) {
        console.warn(
          `  SKIP web screenshot @ ${sizeName}: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
    }

    // Native window screenshot (BrowserWindow.capturePage)
    if (!opts.webOnly) {
      const nativeFilename = `dashboard-native-${sizeName}.png`;
      const nativeFilepath = join(opts.outputDir, nativeFilename);
      try {
        await captureNative(electronApp, nativeFilepath);
        captured++;
        console.log(`  Saved: ${nativeFilename}`);
      } catch (err) {
        console.warn(
          `  SKIP native screenshot @ ${sizeName}: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
    }
  }

  // Cleanup
  console.log('\nClosing Electron app...');
  await electronApp.close();
  mockServer.kill();

  console.log(`\nDone. Captured: ${captured}/${totalCaptures} screenshots`);
  console.log(`Screenshots saved to: ${opts.outputDir}`);
}

main().catch(err => {
  console.error('Fatal error:', err);
  process.exit(1);
});
