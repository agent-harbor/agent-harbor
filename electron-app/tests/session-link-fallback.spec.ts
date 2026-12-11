/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * M9e, the app's fallback (`specs/Intents.md`, "Does";
 * `specs/Handling-AH-URL-Scheme.md` § Intent delivery to session viewers, "No
 * viewer"): a session popup link that no live viewer takes opens the session's
 * task page at the matching panel.
 *
 * What is real: the built Electron app and its link handling from the launch
 * arguments (`handleDeepLink` → `handleSessionLink`), the real `ah` CLI it runs
 * for the link policy and the delivery, and the WebUI it navigates. The `ah`
 * runs in a private home whose control socket does not exist, so the daemon
 * client answers `no-viewer` (`dashboard_lease::deliver_to_viewers`: no daemon,
 * no viewer); no daemon is started, so none is left behind.
 *
 * Stand-in: the WebUI is the repository's mock server, as in every Electron
 * spec here; the task page it serves is not under test, only the route the app
 * opens.
 */

import { test, expect, _electron as electron } from '@playwright/test';
import { mkdtempSync, rmSync, existsSync } from 'fs';
import { tmpdir } from 'os';
import { join, dirname, resolve } from 'path';
import { fileURLToPath } from 'url';
import { resolveElectronExecutable } from './helpers/electron-path';
import { spawnMockServer, type MockServer } from './helpers/mock-server';
import {
  closeElectronApp,
  ELECTRON_LAUNCH_TIMEOUT_MS,
  ELECTRON_TEST_TIMEOUT_MS,
} from './helpers/electron-lifecycle';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

const ciChromiumArgs = process.env.CI
  ? ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-zygote']
  : [];

const SESSION = 'm9e-fallback-1';

/** The `ah` the app runs: `AH_BINARY` when given, else the workspace's debug build. */
function ahBinary(): string {
  const fromEnv = process.env.AH_BINARY;
  if (fromEnv) return fromEnv;
  const target = process.env.CARGO_TARGET_DIR ?? resolve(__dirname, '../../target');
  return join(target, 'debug', 'ah');
}

let mockServer: MockServer;

test.setTimeout(ELECTRON_TEST_TIMEOUT_MS * 2);

test.beforeAll(async () => {
  mockServer = await spawnMockServer();
});

test.afterAll(() => {
  mockServer?.kill();
});

/** Launches the app with `link` on its command line, as the OS does, and
 * returns the route its window settles on. */
async function routeOpenedFor(link: string, expected: RegExp): Promise<string> {
  const home = mkdtempSync(join(tmpdir(), 'ah-m9e-fallback-'));
  const ah = ahBinary();
  expect(existsSync(ah), `the ah binary is at ${ah}`).toBe(true);
  const app = await electron.launch({
    executablePath: resolveElectronExecutable(),
    args: [
      ...ciChromiumArgs,
      `--user-data-dir=${join(home, 'electron')}`,
      join(__dirname, '../dist-electron/index.js'),
      link,
    ],
    timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
    env: {
      ...process.env,
      NODE_ENV: 'test',
      WEBUI_URL: mockServer.url,
      AH_BINARY: ah,
      AH_HOME: join(home, 'ah'),
      XDG_CONFIG_HOME: join(home, 'config'),
      XDG_STATE_HOME: join(home, 'state'),
      AH_DAEMON_CONTROL_SOCK: join(home, 'no-daemon.sock'),
      AH_DAEMON_CLIENT_NO_AUTOSPAWN: '1',
    },
  });
  try {
    const page = await app.firstWindow();
    await page.waitForURL(expected, { timeout: 60_000 });
    const url = new URL(page.url());
    return `${url.pathname}${url.search}`;
  } finally {
    await closeElectronApp(app);
    rmSync(home, { recursive: true, force: true });
  }
}

test.describe('a session link no viewer takes opens the task page at its panel', () => {
  for (const popup of ['cost', 'context', 'account'] as const) {
    test(`the ${popup} popup opens /tasks/<id>?panel=${popup}`, async () => {
      const route = await routeOpenedFor(
        `agent-harbor://session/${SESSION}/popup/${popup}`,
        new RegExp(`/tasks/${SESSION}\\?panel=${popup}$`),
      );
      expect(route).toBe(`/tasks/${SESSION}?panel=${popup}`);
    });
  }

  // The WebUI has no version popup: the link opens the task page with no panel
  // (Intents.md, the same section).
  test('the version popup opens the task page with no panel', async () => {
    const route = await routeOpenedFor(
      `agent-harbor://session/${SESSION}/popup/version`,
      new RegExp(`/tasks/${SESSION}$`),
    );
    expect(route).toBe(`/tasks/${SESSION}`);
  });
});
