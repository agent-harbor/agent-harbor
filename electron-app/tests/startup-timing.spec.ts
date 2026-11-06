/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DAPP-AREQ2 (`specs/Agent-Harbor-GUI.md` § "The App Works and Shows the
 * Fleet"): the main window appears at once with the branded loading page and
 * keeps it until the WebUI has loaded; it is never an empty or black window.
 *
 * The operator saw "a black screen for quite some time before loading the
 * dashboard" (2026-11-05). Two starts are slowed down by 3 s here:
 *
 * - the unpackaged app with a stand-in `ah` whose `ah webui` becomes ready
 *   after 3 s (`helpers/fake-ah-webui.mjs`): the wait for the WebUI
 *   subprocess, which the app spent with nothing in its window;
 * - with `AH_PACKAGED_APP`, the packaged copy (`helpers/packaged-app.ts`)
 *   whose WebUI serves its first page 3 s late.
 *
 * Each asserts the window is visible well before the WebUI is (within
 * VISIBLE_WITHIN_MS of the main process's start, measured by its own
 * `process.uptime()`), that it shows the loading page then (the status line,
 * and a frame that is not uniformly dark: the mark's dots are drawn), and
 * that the WebUI replaces it. The stand-ins are the `ah` (the real one
 * needs the daemon) and the WebUI server (the Electron tests' mock server,
 * which serves the WebUI build). Timings are written to the test's log.
 *
 * Run: yarn workspace agent-harbor-gui run test --project=electron tests/startup-timing.spec.ts
 */

import { test, expect, _electron as electron } from '@playwright/test';
import type { ElectronApplication, Page } from 'playwright';
import { appendFileSync, mkdirSync } from 'fs';
import { mkdtemp, rm } from 'fs/promises';
import { tmpdir } from 'os';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';

import { resolveElectronExecutable } from './helpers/electron-path';
import { spawnMockServer, type MockServer } from './helpers/mock-server';
import {
  closeElectronApp,
  ELECTRON_LAUNCH_TIMEOUT_MS,
  ELECTRON_TEST_TIMEOUT_MS,
} from './helpers/electron-lifecycle';
import {
  copyPackagedApp,
  launchPackagedCopy,
  packagedAppUnderTest,
  startDelayingProxy,
  type DelayingProxy,
  type PackagedCopy,
} from './helpers/packaged-app';

const __dirname = dirname(fileURLToPath(import.meta.url));

test.setTimeout(ELECTRON_TEST_TIMEOUT_MS);

/** How long the WebUI takes to become ready in these tests. */
const WEBUI_DELAY_MS = 3_000;
/**
 * The window must be visible this soon after the main process starts. It
 * includes Electron's own start-up (about 0.5 s on an M1) and is well below
 * WEBUI_DELAY_MS, so a window that waits for the WebUI fails.
 */
const VISIBLE_WITHIN_MS = 2_000;

const LOG_DIR = join(__dirname, '..', 'test-results', 'startup-timing');

function log(name: string, line: string): void {
  mkdirSync(LOG_DIR, { recursive: true });
  appendFileSync(join(LOG_DIR, `${name}.log`), `${new Date().toISOString()} ${line}\n`);
}

interface Visibility {
  /** Main-process uptime (ms) when the window was first seen visible. */
  uptimeMs: number;
  url: string;
}

/** Poll the main process until a window is visible; its uptime and URL then. */
async function firstVisible(app: ElectronApplication): Promise<Visibility> {
  const deadline = Date.now() + 30_000;
  while (Date.now() < deadline) {
    const seen = await app.evaluate(({ BrowserWindow }) => {
      const window = BrowserWindow.getAllWindows().find(w => w.isVisible());
      return window
        ? { uptimeMs: Math.round(process.uptime() * 1000), url: window.webContents.getURL() }
        : null;
    });
    if (seen) return seen;
    await new Promise(resolve => setTimeout(resolve, 25));
  }
  throw new Error('no window became visible within 30 s');
}

/** The loading page's status line in the visible window's current document, or null. */
async function loadingStatusOnScreen(app: ElectronApplication): Promise<string | null> {
  return app.evaluate(async ({ BrowserWindow }) => {
    const window = BrowserWindow.getAllWindows().find(w => w.isVisible());
    if (!window) return null;
    // The frame's, not webContents.executeJavaScript, which waits for a
    // pending navigation to finish.
    return window.webContents.mainFrame.executeJavaScript(
      'document.querySelector(\'[data-testid="app-loading-status"]\')?.textContent ?? null',
    );
  });
}

/** The share of sampled pixels of the visible window that are bright and bluish (the mark's dots). */
async function markPixelShare(app: ElectronApplication): Promise<number> {
  return app.evaluate(async ({ BrowserWindow }) => {
    const window = BrowserWindow.getAllWindows().find(w => w.isVisible());
    if (!window) return 0;
    const image = await window.webContents.capturePage();
    const { width, height } = image.getSize();
    const bitmap = image.toBitmap(); // BGRA
    let bright = 0;
    let sampled = 0;
    for (let y = 0; y < height; y += 2) {
      for (let x = 0; x < width; x += 2) {
        const i = (y * width + x) * 4;
        sampled += 1;
        if (bitmap[i] > 180 && bitmap[i + 1] > 150) bright += 1; // blue and green high: the cyan dots
      }
    }
    return sampled ? bright / sampled : 0;
  });
}

async function assertLoadingStateThenWebui(app: ElectronApplication, name: string): Promise<void> {
  const visible = await firstVisible(app);
  log(
    name,
    `window visible at main-process uptime ${visible.uptimeMs} ms, url ${visible.url.slice(0, 40)}`,
  );
  expect(visible.uptimeMs).toBeLessThan(VISIBLE_WITHIN_MS);
  // It shows the loading page, not a blank window waiting for the WebUI.
  expect(visible.url.startsWith('data:text/html')).toBe(true);
  // Read the status from the document on screen. A Playwright locator would
  // first wait for the WebUI navigation the app has already started (the
  // packaged case loads WEBUI_URL at once), and the loading page is gone by then.
  const status = await loadingStatusOnScreen(app);
  log(name, `loading status on screen: ${JSON.stringify(status)}`);
  expect(status).toMatch(/Starting Agent Harbor…|Connecting…|Loading…/);
  // A capture right after the window appears can come back before its first
  // frame; retry briefly (the loading page is on screen for seconds here).
  let share = 0;
  for (let attempt = 0; attempt < 10 && share <= 0.001; attempt++) {
    share = await markPixelShare(app);
    if (share <= 0.001) await new Promise(resolve => setTimeout(resolve, 100));
  }
  log(name, `mark pixel share of the loading page ${share.toFixed(4)}`);
  expect(share).toBeGreaterThan(0.001);

  // The WebUI replaces it once it is ready: its top bar has rendered.
  const page: Page = await app.firstWindow();
  await expect(page.getByRole('navigation', { name: 'Primary' })).toBeVisible({ timeout: 30_000 });
  const ready = await app.evaluate(() => Math.round(process.uptime() * 1000));
  log(name, `WebUI top bar at main-process uptime ${ready} ms`);
  expect(ready).toBeGreaterThanOrEqual(WEBUI_DELAY_MS);
}

test.describe('startup loading state (DAPP-AREQ2)', () => {
  let server: MockServer | null = null;
  let app: ElectronApplication | undefined;
  let scratch: string | null = null;
  let copy: PackagedCopy | null = null;
  let proxy: DelayingProxy | null = null;

  test.afterEach(async () => {
    await closeElectronApp(app);
    app = undefined;
    server?.kill();
    server = null;
    await proxy?.close();
    proxy = null;
    await copy?.remove();
    copy = null;
    if (scratch) await rm(scratch, { recursive: true, force: true });
    scratch = null;
  });

  test('the window shows the loading page while ah webui starts', async () => {
    test.skip(process.platform === 'win32', 'the stand-in `ah` is a Node script with a shebang');
    server = await spawnMockServer();
    scratch = await mkdtemp(join(tmpdir(), 'ah-startup-timing-'));
    app = await electron.launch({
      executablePath: resolveElectronExecutable(),
      args: [
        join(__dirname, '../dist-electron/index.js'),
        `--user-data-dir=${join(scratch, 'user-data')}`,
      ],
      timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
      env: {
        ...process.env,
        NODE_ENV: 'test',
        AH_HOME: scratch,
        AH_BINARY: join(__dirname, 'helpers', 'fake-ah-webui.mjs'),
        FAKE_AH_UPSTREAM: server.url,
        FAKE_AH_DELAY_MS: String(WEBUI_DELAY_MS),
        WEBUI_URL: '',
      },
    });
    await assertLoadingStateThenWebui(app, 'unpackaged-subprocess');
  });

  test('the packaged app shows the loading page while its WebUI loads', async () => {
    const source = packagedAppUnderTest();
    test.skip(!source, 'set AH_PACKAGED_APP to a built Agent Harbor.app');
    test.skip(process.platform !== 'darwin', 'the packaged app under test is a macOS bundle');
    server = await spawnMockServer();
    proxy = await startDelayingProxy(server.url, WEBUI_DELAY_MS);
    copy = await copyPackagedApp(source!);
    app = await launchPackagedCopy(copy, proxy.url);
    await assertLoadingStateThenWebui(app, 'packaged-webui');
  });
});
