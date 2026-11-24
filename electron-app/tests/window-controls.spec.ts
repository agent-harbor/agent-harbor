/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The main window's OS window controls over the WebUI (Agent-Harbor-GUI.md
 * § Window Management; WUI-SH-9), in the real Electron: the window is
 * created with the platform's options (main/window-controls.ts), the overlay
 * reports where the controls are, and the WebUI's safe-area module
 * (webui/app/src/lib/window-controls.ts, bundled into a stand-in page with
 * the real preload) marks the document from it, drops the mark in full
 * screen and reports the theme's colours. On a Linux tiling WM, `auto` keeps
 * the native frame and nothing is marked.
 *
 * The geometry asserted is Electron 41's on Linux (three 32 px buttons at the
 * right, 54 px tall); on macOS and Windows the test checks only that the
 * mark follows the overlay.
 */

import { test, expect, _electron as electron } from '@playwright/test';
import type { ElectronApplication, Page } from 'playwright';
import { build } from 'esbuild';
import { createServer, type Server } from 'node:http';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { AddressInfo } from 'node:net';

import { resolveElectronExecutable } from './helpers/electron-path';
import {
  closeElectronApp,
  ELECTRON_LAUNCH_TIMEOUT_MS,
  ELECTRON_TEST_TIMEOUT_MS,
} from './helpers/electron-lifecycle';

const __dirname = dirname(fileURLToPath(import.meta.url));
const WEBUI_MODULE = join(__dirname, '../../webui/app/src/lib/window-controls.ts');

const ciChromiumArgs = process.env.CI
  ? ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-zygote']
  : [];

/** Variables that would make `auto` pick the native frame on the test host. */
const TILING_ENV = [
  'XDG_CURRENT_DESKTOP',
  'XDG_SESSION_DESKTOP',
  'DESKTOP_SESSION',
  'HYPRLAND_INSTANCE_SIGNATURE',
  'SWAYSOCK',
  'I3SOCK',
  'NIRI_SOCKET',
];

let server: Server;
let pageUrl: string;

test.setTimeout(ELECTRON_TEST_TIMEOUT_MS);

test.beforeAll(async () => {
  // The WebUI's module, as the client entries call it at start.
  const bundle = await build({
    entryPoints: [WEBUI_MODULE],
    bundle: true,
    format: 'iife',
    globalName: 'windowControls',
    write: false,
    platform: 'browser',
  });
  const script = bundle.outputFiles[0]!.text;
  const html = `<!doctype html><html><head><style>
    :root { --surface-chrome: #111a2e; --text-secondary: #abaab1; }
    :root.light { --surface-chrome: #ffffff; --text-secondary: #4b5563; }
    body { margin: 0; background: #05070d; }
  </style><script>${script}
    windowControls.applyWindowControls();
  </script></head><body><header class="window-titlebar" style="height:54px"><button>Menu</button></header></body></html>`;
  server = createServer((_req, res) => {
    res.writeHead(200, { 'content-type': 'text/html' });
    res.end(html);
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  pageUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}/`;
});

test.afterAll(async () => {
  await new Promise(resolve => server?.close(resolve));
});

async function launch(
  extraEnv: Record<string, string>,
): Promise<{ app: ElectronApplication; page: Page; home: string }> {
  const home = mkdtempSync(join(tmpdir(), 'ah-winctl-'));
  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries(process.env)) {
    if (v !== undefined && !TILING_ENV.includes(k)) env[k] = v;
  }
  const app = await electron.launch({
    executablePath: resolveElectronExecutable(),
    args: [...ciChromiumArgs, join(__dirname, '../dist-electron/index.js')],
    timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
    env: { ...env, NODE_ENV: 'test', WEBUI_URL: pageUrl, AH_HOME: home, ...extraEnv },
  });
  const page = await app.firstWindow();
  await page.waitForURL(url => url.toString().startsWith(pageUrl), { timeout: 60_000 });
  await page.waitForLoadState('domcontentloaded');
  return { app, page, home };
}

function rootMark(page: Page) {
  return page.evaluate(() => {
    const root = document.documentElement;
    const overlay = (
      navigator as Navigator & {
        windowControlsOverlay?: { visible: boolean; getTitlebarAreaRect(): DOMRect };
      }
    ).windowControlsOverlay;
    return {
      side: root.getAttribute('data-window-controls'),
      insetStart: root.style.getPropertyValue('--window-controls-inset-start'),
      insetEnd: root.style.getPropertyValue('--window-controls-inset-end'),
      titlebarHeight: root.style.getPropertyValue('--window-titlebar-height'),
      visible: overlay?.visible ?? false,
      rect: overlay?.getTitlebarAreaRect().toJSON(),
      width: window.innerWidth,
    };
  });
}

test.describe('window controls overlay', () => {
  test('auto: the overlay, the WebUI marked from its geometry, cleared in full screen', async () => {
    const { app, page, home } = await launch({ XDG_CURRENT_DESKTOP: 'GNOME' });
    try {
      await expect.poll(async () => (await rootMark(page)).side).not.toBeNull();
      const mark = await rootMark(page);
      expect(mark.visible).toBe(true);
      if (process.platform === 'linux') {
        // Electron 41 draws three 32 px buttons at the right, as tall as the
        // overlay (the free area can end a pixel early: the frame's edge).
        expect(mark).toMatchObject({ side: 'end', insetStart: '0px', titlebarHeight: '54px' });
        const insetEnd = Number.parseInt(mark.insetEnd, 10);
        expect(insetEnd).toBeGreaterThanOrEqual(96);
        expect(insetEnd).toBeLessThanOrEqual(98);
        expect(mark.rect).toMatchObject({ x: 0, y: 0, height: 54, width: mark.width - insetEnd });
      } else if (process.platform === 'darwin') {
        expect(mark.side).toBe('start');
      } else {
        expect(mark.side).toBe('end');
      }
      // A theme change sends the new colours; the main process repaints the
      // overlay with them (it must not throw on Linux, where it applies).
      await page.evaluate(() => document.documentElement.classList.add('light'));
      await page.waitForTimeout(300);
      expect(app.process().exitCode).toBeNull();

      await app.evaluate(({ BrowserWindow }) =>
        BrowserWindow.getAllWindows()[0]!.setFullScreen(true),
      );
      await expect.poll(async () => (await rootMark(page)).side, { timeout: 10_000 }).toBeNull();
      await app.evaluate(({ BrowserWindow }) =>
        BrowserWindow.getAllWindows()[0]!.setFullScreen(false),
      );
      await expect
        .poll(async () => (await rootMark(page)).side, { timeout: 10_000 })
        .not.toBeNull();
    } finally {
      await closeElectronApp(app);
      rmSync(home, { recursive: true, force: true });
    }
  });

  test('auto on a Linux tiling WM: the native frame, nothing marked', async () => {
    test.skip(process.platform !== 'linux', 'the tiling-WM fallback is Linux only');
    const { app, page, home } = await launch({ XDG_CURRENT_DESKTOP: 'Hyprland' });
    try {
      await page.waitForTimeout(1000);
      const mark = await rootMark(page);
      expect(mark.visible).toBe(false);
      expect(mark.side).toBeNull();
    } finally {
      await closeElectronApp(app);
      rmSync(home, { recursive: true, force: true });
    }
  });
});
