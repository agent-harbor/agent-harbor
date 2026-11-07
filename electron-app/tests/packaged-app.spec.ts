/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DAPP-AREQ1 (`specs/Agent-Harbor-GUI.md` § "The App Works and Shows the
 * Fleet"): a built `Agent Harbor.app` loads its preload, answers IPC and
 * responds to clicks.
 *
 * On 2026-11-05 the Nix-built app of agent-harbor f0c31f91 had no
 * `dist-electron/renderer/preload.mjs`: DevTools reported "Unable to load
 * preload script" (ENOENT), the main window had no `window.electronAPI`, and
 * the operator could not use the app. This test runs the real bundle (its
 * Electron, main process, preload and the WebUI it loads), copied and
 * isolated as `helpers/packaged-app.ts` describes. The WebUI is served by
 * the Electron tests' Node mock server (`webui/mock-server`), the one stand-in:
 * the real one is `ah webui`, whose daemon these tests must not touch.
 *
 * Run (macOS, with a built app):
 *   AH_PACKAGED_APP="$(nix build --print-out-paths .#agent-harbor-macos-app)/Applications/Agent Harbor.app" \
 *     yarn workspace agent-harbor-gui run test --project=electron tests/packaged-app.spec.ts
 *
 * Pointed at the payload of f0c31f91 (a copy of a built app with
 * `Contents/Resources/app/dist-electron/renderer/preload.mjs` removed), it
 * fails: there is no `window.electronAPI`.
 */

import { test, expect } from '@playwright/test';
import type { ElectronApplication } from 'playwright';
import { existsSync, readFileSync } from 'fs';
import { join } from 'path';

import { closeElectronApp, ELECTRON_TEST_TIMEOUT_MS } from './helpers/electron-lifecycle';
import { spawnMockServer, type MockServer } from './helpers/mock-server';
import {
  copyPackagedApp,
  launchPackagedCopy,
  packagedAppUnderTest,
  type PackagedCopy,
} from './helpers/packaged-app';

test.setTimeout(ELECTRON_TEST_TIMEOUT_MS);

const appUnderTest = packagedAppUnderTest();

test.describe('packaged app (DAPP-AREQ1)', () => {
  test.skip(!appUnderTest, 'set AH_PACKAGED_APP to a built Agent Harbor.app');
  test.skip(process.platform !== 'darwin', 'the packaged app under test is a macOS bundle');

  let server: MockServer | null = null;
  let copy: PackagedCopy | null = null;
  let app: ElectronApplication | undefined;

  test.afterEach(async () => {
    await closeElectronApp(app);
    app = undefined;
    server?.kill();
    server = null;
    await copy?.remove();
    copy = null;
  });

  test('loads its preload, answers IPC and opens Account limits from the top bar menu', async () => {
    server = await spawnMockServer();
    copy = await copyPackagedApp(appUnderTest!);
    app = await launchPackagedCopy(copy, server.url);

    // Every preload failure of every window from now on, as Electron
    // reports it. Windows that already exist may have failed before this
    // runs; the electronAPI check below covers the main window either way.
    const preloadErrors: string[] = [];
    await app.evaluate(({ app: electronApp, webContents }) => {
      const store = globalThis as Record<string, unknown>;
      store.__preloadErrors ??= [];
      const record = (contents: Electron.WebContents) =>
        contents.on('preload-error', (_event, path, error) => {
          (store.__preloadErrors as string[]).push(`${path}: ${error.message}`);
        });
      webContents.getAllWebContents().forEach(record);
      electronApp.on('web-contents-created', (_event, contents) => record(contents));
    });

    const page = await app.firstWindow();
    await page.waitForSelector('#app', { timeout: 60_000 });

    // The preload ran: its bridge is there and IPC answers.
    expect(
      await page.evaluate(() => typeof (window as { electronAPI?: unknown }).electronAPI),
    ).toBe('object');
    const version = await page.evaluate(() =>
      (
        window as unknown as { electronAPI: { getAppVersion(): Promise<string> } }
      ).electronAPI.getAppVersion(),
    );
    expect(version).toBe(copy.version);

    // Clicks work: the top bar's menu opens, and its "Account limits" opens
    // the dashboard (b90cd4cd3 moved the entry into the menu).
    await page.getByTestId('nav-hamburger-menu').click();
    const entry = page.getByTestId('nav-hamburger-menu-panel').getByRole('link', {
      name: 'Account limits',
    });
    await expect(entry).toBeVisible({ timeout: 30_000 });
    await entry.click();
    await expect(page).toHaveURL(/\/portal\/account-limits$/, { timeout: 30_000 });
    await expect(page.getByTestId('account-limits-page')).toBeVisible({ timeout: 30_000 });

    preloadErrors.push(
      ...((await app.evaluate(
        () => ((globalThis as Record<string, unknown>).__preloadErrors as string[]) ?? [],
      )) as string[]),
    );
    expect(preloadErrors).toEqual([]);

    // What DevTools showed the operator never reaches the renderer log.
    const rendererLog = join(copy.home, '.config', 'agent-harbor-gui', 'logs', 'renderer.log');
    const logged = existsSync(rendererLog) ? readFileSync(rendererLog, 'utf8') : '';
    expect(logged).not.toContain('Unable to load preload script');
  });
});
