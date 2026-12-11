/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * M9e, a session link from the OS on Linux (`specs/Handling-AH-URL-Scheme.md`;
 * `specs/Intents.md` § Open a session popup, "From `os`"): the desktop's URL
 * handler registration routes an `agent-harbor://` link to the app, and the app
 * runs it. With no live viewer of the session the app opens its task page at
 * the popup's panel.
 *
 * What is real: `xdg-mime` and `xdg-open` from the host, the built Electron
 * app started by `xdg-open` through a `.desktop` handler, its link handling,
 * and the real `ah` CLI it runs. Everything runs in a private home: the
 * handler is registered in its own `mimeapps.list`, and `ah`'s control socket
 * there does not exist, so delivery answers `no-viewer` without a daemon.
 *
 * The app is not attached to Playwright (the OS starts it), so what it did is
 * read from its own log, which the `.desktop` handler captures. Every process
 * the handler started is killed when the test ends.
 */

import { test, expect } from '@playwright/test';
import { execFileSync, spawn, spawnSync } from 'child_process';
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'fs';
import { tmpdir } from 'os';
import { dirname, join, resolve } from 'path';
import { fileURLToPath } from 'url';
import { resolveElectronExecutable } from './helpers/electron-path';
import { spawnMockServer, type MockServer } from './helpers/mock-server';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

const SESSION = 'm9e-os-link-1';
const DESKTOP = 'ah-m9e-os-link.desktop';

test.skip(process.platform !== 'linux', 'xdg-mime and xdg-open are the Linux URL handler');

/** The `ah` the app runs: `AH_BINARY` when given, else the workspace's debug build. */
function ahBinary(): string {
  if (process.env.AH_BINARY) return process.env.AH_BINARY;
  const target = process.env.CARGO_TARGET_DIR ?? resolve(__dirname, '../../target');
  return join(target, 'debug', 'ah');
}

/** The pids whose command line names `marker`. */
function pidsNaming(marker: string): number[] {
  const out = spawnSync('pgrep', ['-f', marker], { encoding: 'utf8' }).stdout ?? '';
  return out
    .split('\n')
    .map(line => Number(line.trim()))
    .filter(pid => Number.isInteger(pid) && pid > 0 && pid !== process.pid);
}

let mockServer: MockServer;
let home: string;

test.setTimeout(180_000);

test.beforeAll(async () => {
  mockServer = await spawnMockServer();
  home = mkdtempSync(join(tmpdir(), 'ah-m9e-os-link-'));
});

test.afterAll(() => {
  // The handler's app is not ours to close through Playwright: kill every
  // process started under this private home.
  for (const pid of pidsNaming(home)) {
    try {
      process.kill(pid, 'SIGKILL');
    } catch {
      // already gone
    }
  }
  mockServer?.kill();
  if (home) rmSync(home, { recursive: true, force: true });
});

test('xdg-open delivers an agent-harbor session link to the app, which opens the task page at its panel', async () => {
  const ah = ahBinary();
  expect(existsSync(ah), `the ah binary is at ${ah}`).toBe(true);
  const electronPath = resolveElectronExecutable();
  expect(electronPath, 'the Electron executable').toBeTruthy();

  const dataHome = join(home, 'data');
  const configHome = join(home, 'config');
  const applications = join(dataHome, 'applications');
  mkdirSync(applications, { recursive: true });
  mkdirSync(configHome, { recursive: true });
  const log = join(home, 'app.log');

  // The handler the desktop runs: the built app with the link as its argument,
  // in the private home, its output captured.
  const launcher = join(home, 'launch-app.sh');
  writeFileSync(
    launcher,
    [
      '#!/bin/sh',
      `export NODE_ENV=test WEBUI_URL='${mockServer.url}' AH_BINARY='${ah}'`,
      `export AH_HOME='${join(home, 'ah')}' XDG_STATE_HOME='${join(home, 'state')}'`,
      `export AH_DAEMON_CONTROL_SOCK='${join(home, 'no-daemon.sock')}' AH_DAEMON_CLIENT_NO_AUTOSPAWN=1`,
      `exec '${electronPath}' --no-sandbox --disable-gpu --user-data-dir='${join(home, 'electron')}' '${join(__dirname, '../dist-electron/index.js')}' "$1" >> '${log}' 2>&1`,
      '',
    ].join('\n'),
  );
  chmodSync(launcher, 0o755);
  writeFileSync(
    join(applications, DESKTOP),
    [
      '[Desktop Entry]',
      'Type=Application',
      'Name=Agent Harbor (M9e OS link test)',
      `Exec=${launcher} %u`,
      'MimeType=x-scheme-handler/agent-harbor;',
      'NoDisplay=true',
      '',
    ].join('\n'),
  );

  const env = {
    ...process.env,
    HOME: home,
    XDG_DATA_HOME: dataHome,
    XDG_CONFIG_HOME: configHome,
    XDG_DATA_DIRS: dataHome,
    // No desktop environment: xdg-open takes the generic path through mimeapps.list.
    XDG_CURRENT_DESKTOP: '',
    DESKTOP_SESSION: '',
    BROWSER: '',
  };

  execFileSync('xdg-mime', ['default', DESKTOP, 'x-scheme-handler/agent-harbor'], { env });
  const registered = execFileSync(
    'xdg-mime',
    ['query', 'default', 'x-scheme-handler/agent-harbor'],
    {
      env,
      encoding: 'utf8',
    },
  ).trim();
  expect(registered).toBe(DESKTOP);

  const link = `agent-harbor://session/${SESSION}/popup/cost`;
  // With no desktop environment xdg-open runs the handler in the foreground
  // and returns when the app exits, so it is started detached; what it did is
  // read from the app's log below.
  const opener = spawn('xdg-open', [link], { env, detached: true, stdio: 'ignore' });
  opener.unref();

  // The app logs the link it was given and, with no viewer, the fallback.
  await expect
    .poll(() => (existsSync(log) ? readFileSync(log, 'utf8') : ''), { timeout: 90_000 })
    .toContain(`Handling deep link: ${link}`);
  await expect
    .poll(() => readFileSync(log, 'utf8'), { timeout: 60_000 })
    .toContain('Session link not taken by a viewer (no-viewer); opening the task page');
});
