/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Account limits in the desktop app (`specs/Account-Limits-Dashboard.md`
 * § Electron app, milestone AL21): the application menu's "Account limits"
 * opens the dashboard, which shows the seeded accounts, and its data requests
 * carry the GUI token while a browser-automation window's request does not.
 *
 * Mock justification: the WebUI is served by the Electron tests' Node mock
 * server, whose account limits routes return fixed, invented accounts and
 * record each request's `Authorization` header
 * (`webui/mock-server/src/account-limits.ts`); the daemon's real handler and
 * its data-auth gate are covered by the Rust tests and the WebUI e2e suite.
 * `ah` is replaced by a two-line script that answers `ah webui --gui-token`
 * with an invented credential for the mock server's origin, because the real
 * command asks the real daemon for a real token. Everything else is the real
 * app: its main process, its menu, its token injection
 * (`daemon-ui-token.ts`) and the WebUI bundle.
 *
 * Run with:
 *   yarn workspace agent-harbor-gui run test --project=electron tests/account-limits.spec.ts
 */

import { test, expect, _electron as electron } from '@playwright/test';
import type { ElectronApplication, Page } from 'playwright';
import { chmod, mkdtemp, rm, writeFile } from 'fs/promises';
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

const __dirname = dirname(fileURLToPath(import.meta.url));

test.setTimeout(ELECTRON_TEST_TIMEOUT_MS);

/** The invented GUI token the fake `ah` hands the app. Not a real credential. */
const FIXTURE_TOKEN = 'al21-invented-gui-token';
const EXPECTED_AUTHORIZATION = `AhUiToken ${FIXTURE_TOKEN}`;

const ciChromiumArgs = process.env.CI
  ? ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-zygote']
  : [];

interface RecordedRequest {
  method: string;
  path: string;
  authorization: string | null;
  probe: string | null;
}

async function recordedRequests(server: MockServer): Promise<RecordedRequest[]> {
  const response = await fetch(`${server.url}/__mock__/account-limits/requests`);
  const body = (await response.json()) as { requests: RecordedRequest[] };
  return body.requests;
}

/** Write a stand-in `ah` that answers `webui --gui-token` for `origin`. */
async function writeFakeAh(dir: string, origin: string): Promise<string> {
  const path = join(dir, 'ah');
  const credential = JSON.stringify({ url: `${origin}/`, token: FIXTURE_TOKEN });
  await writeFile(
    path,
    [
      '#!/bin/sh',
      '# AL21 Electron test fixture: an invented GUI credential for the mock server.',
      'case " $* " in',
      `  *" --gui-token "*) printf '%s\\n' '${credential}' ;;`,
      '  *) exit 2 ;;',
      'esac',
      '',
    ].join('\n'),
  );
  await chmod(path, 0o755);
  return path;
}

test.describe('Account limits menu entry', () => {
  // The stand-in `ah` is a POSIX shell script.
  test.skip(process.platform === 'win32', 'the fixture `ah` is a shell script');

  let server: MockServer | null = null;
  let app: ElectronApplication | undefined;
  let scratch: string | null = null;

  test.afterEach(async () => {
    await closeElectronApp(app);
    app = undefined;
    server?.kill();
    server = null;
    if (scratch) await rm(scratch, { recursive: true, force: true });
    scratch = null;
  });

  test('Account limits menu entry opens the dashboard with seeded windows', async () => {
    server = await spawnMockServer();
    scratch = await mkdtemp(join(tmpdir(), 'ah-al21-electron-'));
    const fakeAh = await writeFakeAh(scratch, server.url);

    app = await electron.launch({
      executablePath: resolveElectronExecutable(),
      args: [
        ...ciChromiumArgs,
        join(__dirname, '../dist-electron/index.js'),
        `--user-data-dir=${join(scratch, 'user-data')}`,
      ],
      timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
      env: {
        ...process.env,
        NODE_ENV: 'test',
        WEBUI_URL: server.url,
        AH_BINARY: fakeAh,
        AH_GUI_TOKEN_WITH_WEBUI_URL: '1',
      },
    });
    const page: Page = await app.firstWindow();
    await page.waitForSelector('#app', { timeout: 30_000 });

    // Open the dashboard the way the operator does: the application menu.
    await app.evaluate(({ Menu }) => {
      const item = Menu.getApplicationMenu()?.getMenuItemById('account-limits');
      if (!item) throw new Error('no "Account limits" item in the application menu');
      if (item.label !== 'Account limits') throw new Error(`menu item reads ${item.label}`);
      item.click();
    });

    await expect(page).toHaveURL(/\/portal\/account-limits$/, { timeout: 30_000 });
    const dashboard = page.getByTestId('account-limits-page');
    await expect(dashboard).toBeVisible({ timeout: 30_000 });
    await expect(dashboard.getByTestId('account-limits-sign-in-required')).toHaveCount(0);
    // Stable content only (account ids and percentages), so the assertions
    // hold whether the accounts are drawn as cards or as table rows.
    const work = dashboard.locator('[data-account-id="claude:al21-work"]');
    const side = dashboard.locator('[data-account-id="codex:al21-side"]');
    await expect(work).toBeVisible({ timeout: 30_000 });
    await expect(side).toBeVisible();
    await expect(work).toContainText(/73\s?%/);
    await expect(work).toContainText(/41\s?%/);
    await expect(side).toContainText(/100\s?%/);

    // The dashboard's own data requests (the list and its stream) carried
    // the GUI token.
    await expect
      .poll(
        async () =>
          (await recordedRequests(server!)).filter(
            request => request.probe === null && request.path === '/api/v1/account-limits/events',
          ).length,
        { timeout: 15_000 },
      )
      .toBeGreaterThan(0);
    const dashboardRequests = (await recordedRequests(server)).filter(
      request => request.probe === null,
    );
    expect(dashboardRequests.map(request => request.path)).toContain('/api/v1/account-limits');
    for (const request of dashboardRequests) {
      expect(request.authorization, request.path).toBe(EXPECTED_AUTHORIZATION);
    }

    // The same request from the GUI window and from a browser-automation
    // window: these share the app's default session (an automation profile
    // that is the app's own), so only the window tells them apart.
    const guiStatus = await page.evaluate(async name => {
      const response = await fetch('/api/v1/account-limits', {
        headers: { 'X-AH-Test-Probe': name },
      });
      return response.status;
    }, 'gui-window');
    expect(guiStatus).toBe(200);
    const automationStatus = await app.evaluate(
      async ({ BrowserWindow }, { origin, script }) => {
        const window = new BrowserWindow({ show: false });
        try {
          await window.loadURL(`${origin}/health`);
          return (await window.webContents.executeJavaScript(script)) as number;
        } finally {
          window.destroy();
        }
      },
      {
        origin: server.url,
        script:
          "fetch('/api/v1/account-limits', { headers: { 'X-AH-Test-Probe': 'automation-window' } })" +
          '.then(response => response.status)',
      },
    );
    expect(automationStatus).toBe(200);

    const probes = (await recordedRequests(server)).filter(request => request.probe !== null);
    const byProbe = (name: string) => probes.filter(request => request.probe === name);
    expect(byProbe('gui-window')).toHaveLength(1);
    expect(byProbe('gui-window')[0]?.authorization).toBe(EXPECTED_AUTHORIZATION);
    expect(byProbe('automation-window')).toHaveLength(1);
    expect(byProbe('automation-window')[0]?.authorization).toBeNull();
  });
});
