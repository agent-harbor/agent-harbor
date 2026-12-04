/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * M9e, the confirmation of a session link from the OS (`specs/Intents.md`
 * § Open a session popup, "From `os`"; § Deciding): with
 * `intents.from-links.session-popup = "ask"` in the user's file, a popup link
 * asks first. Cancel and the 60 s timeout deliver nothing and open nothing; a
 * second link while the confirmation is open is refused; Confirm before the
 * 500 ms arming delay is refused; Confirm after it runs the link, which with no
 * live viewer opens the task page at its panel.
 *
 * What is real: the built app, its link handling (the `second-instance` path
 * a link takes on Linux while the app runs), the real `ah` reading the real
 * setting from the private home's config file, the decision, the gate, the
 * timing and the delivery (no daemon, so `no-viewer`).
 *
 * Stand-in, and why: the native dialog. A headless test cannot click a
 * native message box, so `dialog.showMessageBox` is replaced in the running
 * main process by one that records the message and answers when the test says
 * (or not at all, closing on the abort signal at the timeout, as the real one
 * does). Only the dialog's rendering and the user's click are replaced.
 */

import { test, expect, _electron as electron } from '@playwright/test';
import type { ElectronApplication, Page } from 'playwright';
import { mkdirSync, mkdtempSync, rmSync, existsSync, writeFileSync } from 'fs';
import { tmpdir } from 'os';
import { dirname, join, resolve } from 'path';
import { fileURLToPath } from 'url';
import { resolveElectronExecutable } from './helpers/electron-path';
import { spawnMockServer, type MockServer } from './helpers/mock-server';
import { closeElectronApp, ELECTRON_LAUNCH_TIMEOUT_MS } from './helpers/electron-lifecycle';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

const ciChromiumArgs = process.env.CI
  ? ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-zygote']
  : [];

const SESSION = 'm9e-confirm-1';
const LINK = `agent-harbor://session/${SESSION}/popup/cost`;
const ARMED_MS = 800; // past the 500 ms arming delay

/** The `ah` the app runs: `AH_BINARY` when given, else the workspace's debug build. */
function ahBinary(): string {
  if (process.env.AH_BINARY) return process.env.AH_BINARY;
  const target = process.env.CARGO_TARGET_DIR ?? resolve(__dirname, '../../target');
  return join(target, 'debug', 'ah');
}

let mockServer: MockServer;
let home: string;
let app: ElectronApplication;
let page: Page;
let log = '';

test.describe.configure({ mode: 'serial' });
test.setTimeout(150_000);

test.beforeAll(async () => {
  mockServer = await spawnMockServer();
  home = mkdtempSync(join(tmpdir(), 'ah-m9e-confirm-'));
  // The user's own file asks for the confirmation (`ah` reads it under AH_HOME).
  mkdirSync(join(home, 'ah'), { recursive: true });
  writeFileSync(join(home, 'ah', 'config.toml'), '[intents.from-links]\nsession-popup = "ask"\n');
  const ah = ahBinary();
  expect(existsSync(ah), `the ah binary is at ${ah}`).toBe(true);
  app = await electron.launch({
    executablePath: resolveElectronExecutable(),
    args: [
      ...ciChromiumArgs,
      `--user-data-dir=${join(home, 'electron')}`,
      join(__dirname, '../dist-electron/index.js'),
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
  app.process().stdout?.on('data', chunk => (log += String(chunk)));
  app.process().stderr?.on('data', chunk => (log += String(chunk)));
  page = await app.firstWindow();
  await page.waitForLoadState('domcontentloaded');

  // The native dialog, replaced: it records each message and resolves when the
  // test answers, or with Cancel when its abort signal fires (the timeout).
  await app.evaluate(({ dialog }) => {
    const g = globalThis as unknown as {
      m9eDialog: { messages: string[]; answer?: (r: number) => void; immediate?: number };
    };
    g.m9eDialog = { messages: [] };
    const fake = (...args: unknown[]) =>
      new Promise(resolveAnswer => {
        const options = (args.length > 1 ? args[1] : args[0]) as {
          message: string;
          signal?: AbortSignal;
        };
        g.m9eDialog.messages.push(options.message);
        // An answer set up beforehand is given at once (a click with no delay).
        if (g.m9eDialog.immediate !== undefined) {
          const response = g.m9eDialog.immediate;
          g.m9eDialog.immediate = undefined;
          resolveAnswer({ response, checkboxChecked: false });
          return;
        }
        g.m9eDialog.answer = (response: number) =>
          resolveAnswer({ response, checkboxChecked: false });
        options.signal?.addEventListener('abort', () =>
          resolveAnswer({ response: 0, checkboxChecked: false }),
        );
      });
    (dialog as unknown as { showMessageBox: typeof fake }).showMessageBox = fake;
  });
});

test.afterAll(async () => {
  await closeElectronApp(app);
  mockServer?.kill();
  if (home) rmSync(home, { recursive: true, force: true });
});

/** Opens `LINK` in the running app the way a second instance does on Linux. */
async function openLink(): Promise<void> {
  await app.evaluate(({ app: electronApp }, url) => {
    electronApp.emit('second-instance', {}, ['/opt/agent-harbor/agent-harbor', url], '/');
  }, LINK);
}

async function dialogsShown(): Promise<string[]> {
  return app.evaluate(
    () => (globalThis as unknown as { m9eDialog: { messages: string[] } }).m9eDialog.messages,
  );
}

async function answer(response: 0 | 1): Promise<void> {
  await app.evaluate((_e, r) => {
    (globalThis as unknown as { m9eDialog: { answer: (x: number) => void } }).m9eDialog.answer(r);
  }, response);
}

/** The log lines naming an outcome of this session's link, in order. */
function outcomes(): string[] {
  return log
    .split('\n')
    .filter(line => line.includes('Session link not run') || line.includes('opening the task page'))
    .map(line => line.trim());
}

async function waitForOutcomes(count: number): Promise<string[]> {
  await expect.poll(() => outcomes().length, { timeout: 90_000 }).toBeGreaterThanOrEqual(count);
  return outcomes();
}

test('cancel delivers nothing and opens nothing', async () => {
  await openLink();
  await expect.poll(async () => (await dialogsShown()).length).toBe(1);
  expect((await dialogsShown())[0]).toBe(`Open the cost popup for session ${SESSION}?`);
  await answer(0);
  const seen = await waitForOutcomes(1);
  expect(seen[0]).toContain('Session link not run (cancelled)');
  expect(new URL(page.url()).pathname).not.toContain('/tasks/');
});

test('a second link while the confirmation is open is refused', async () => {
  await openLink();
  await expect.poll(async () => (await dialogsShown()).length).toBe(2);
  await openLink();
  const busy = await waitForOutcomes(2);
  expect(busy[1]).toContain('Session link not run (busy)');
  expect(await dialogsShown()).toHaveLength(2);
  await answer(0);
  const seen = await waitForOutcomes(3);
  expect(seen[2]).toContain('Session link not run (cancelled)');
  expect(new URL(page.url()).pathname).not.toContain('/tasks/');
});

test('confirm before the arming delay is refused', async () => {
  await app.evaluate(() => {
    (globalThis as unknown as { m9eDialog: { immediate?: number } }).m9eDialog.immediate = 1;
  });
  await openLink();
  await expect.poll(async () => (await dialogsShown()).length).toBe(3);
  const seen = await waitForOutcomes(4);
  expect(seen[3]).toContain('Session link not run (refused-early)');
  expect(new URL(page.url()).pathname).not.toContain('/tasks/');
});

test('no answer within the timeout delivers nothing', async () => {
  await openLink();
  await expect.poll(async () => (await dialogsShown()).length).toBe(4);
  const seen = await waitForOutcomes(5);
  expect(seen[4]).toContain('Session link not run (timed-out)');
  expect(new URL(page.url()).pathname).not.toContain('/tasks/');
});

test('confirm after the arming delay runs the link: the task page at its panel', async () => {
  await openLink();
  await expect.poll(async () => (await dialogsShown()).length).toBe(5);
  await page.waitForTimeout(ARMED_MS);
  await answer(1);
  const seen = await waitForOutcomes(6);
  expect(seen[5]).toContain(
    'Session link not taken by a viewer (no-viewer); opening the task page',
  );
  await page.waitForURL(new RegExp(`/tasks/${SESSION}\\?panel=cost$`), { timeout: 30_000 });
});
