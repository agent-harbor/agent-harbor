/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Launch a built `Agent Harbor.app` under Playwright without disturbing the
 * machine (DAPP-AREQ1/2, `specs/Agent-Harbor-GUI.md`).
 *
 * The app under test is the one `AH_PACKAGED_APP` names (for example the Nix
 * build's `result/Applications/Agent Harbor.app`). It is copied to a
 * temporary directory, and the copy is what runs, the way
 * `scripts/check-gui-reports-missing-background-process.sh` runs one:
 *
 * - the Background Process binary is deleted from the copy, so the app
 *   records it as missing and neither starts it nor registers a login item
 *   (a running one would hold the microphone where always-on voice is set);
 * - `AH_HOME` is a temporary directory, so `userData`, its logs and the
 *   `webui.pid` the app reads are isolated;
 * - `WEBUI_URL` points at a server the test runs, so no `ah webui` starts and
 *   no daemon is reached;
 * - `PLAYWRIGHT_TEST=1`, so the copy registers no `agent-harbor://` handler
 *   and takes no single-instance lock.
 *
 * Playwright can drive the Nix-built app because it is assembled without
 * electron-builder's `afterPack` fuse flips (B10 in the GUI spec); the DMG's
 * hardened fuses turn the inspector off.
 */

import { _electron as electron } from '@playwright/test';
import type { ElectronApplication } from 'playwright';
import { execFile } from 'child_process';
import { mkdtemp, rm } from 'fs/promises';
import { existsSync, readFileSync } from 'fs';
import { createServer, request, type Server } from 'http';
import type { AddressInfo } from 'net';
import { tmpdir } from 'os';
import { join } from 'path';
import { promisify } from 'util';
import { ELECTRON_LAUNCH_TIMEOUT_MS } from './electron-lifecycle';

const execFileAsync = promisify(execFile);

/** The app under test, or null when `AH_PACKAGED_APP` is unset. */
export function packagedAppUnderTest(): string | null {
  const app = process.env.AH_PACKAGED_APP;
  return app && app.length > 0 ? app : null;
}

const BACKGROUND_BINARY = join(
  'Contents',
  'Library',
  'LoginItems',
  'Agent Harbor Background Process.app',
  'Contents',
  'MacOS',
  'ah-background',
);

export interface PackagedCopy {
  /** The copy's `Agent Harbor.app`. */
  app: string;
  /** The copy's main executable. */
  executable: string;
  /** The `AH_HOME` the copy runs with. */
  home: string;
  /** `CFBundleShortVersionString` of the copy. */
  version: string;
  /** Remove the copy and its `AH_HOME`. */
  remove(): Promise<void>;
}

/** Copy `source` (an `Agent Harbor.app`) to a temporary directory, ready to launch. */
export async function copyPackagedApp(source: string): Promise<PackagedCopy> {
  if (process.platform !== 'darwin') {
    throw new Error('copyPackagedApp: the packaged app under test is a macOS bundle');
  }
  if (!existsSync(join(source, 'Contents', 'Info.plist'))) {
    throw new Error(`AH_PACKAGED_APP is not an app bundle: ${source}`);
  }
  const root = await mkdtemp(join(tmpdir(), 'ah-packaged-app-'));
  const app = join(root, 'Agent Harbor.app');
  // ditto keeps the bundle's symlinks, modes and signatures.
  await execFileAsync('/usr/bin/ditto', [source, app]);
  // The store copy is read-only; the copy must be writable to edit and remove.
  await execFileAsync('/bin/chmod', ['-R', 'u+w', app]);
  await rm(join(app, BACKGROUND_BINARY), { force: true });
  const home = join(root, 'ah-home');
  const plist = readFileSync(join(app, 'Contents', 'Info.plist'), 'utf8');
  const version = /<key>CFBundleShortVersionString<\/key>\s*<string>([^<]+)<\/string>/.exec(
    plist,
  )?.[1];
  if (!version) throw new Error(`no CFBundleShortVersionString in ${app}`);
  return {
    app,
    executable: join(app, 'Contents', 'MacOS', 'Agent Harbor'),
    home,
    version,
    remove: () => rm(root, { recursive: true, force: true }),
  };
}

/** Launch `copy` with its WebUI at `webuiUrl`. */
export async function launchPackagedCopy(
  copy: PackagedCopy,
  webuiUrl: string,
): Promise<ElectronApplication> {
  return electron.launch({
    executablePath: copy.executable,
    args: [],
    timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
    env: {
      ...process.env,
      AH_HOME: copy.home,
      WEBUI_URL: webuiUrl,
      PLAYWRIGHT_TEST: '1',
    },
  });
}

export interface DelayingProxy {
  url: string;
  close(): Promise<void>;
}

/**
 * A loopback proxy to `upstream` that holds every page request (a request
 * that accepts `text/html`) for `delayMs` before relaying it: a WebUI that is
 * slow to serve its first page.
 */
export async function startDelayingProxy(
  upstream: string,
  delayMs: number,
): Promise<DelayingProxy> {
  const target = new URL(upstream);
  const server: Server = createServer((req, res) => {
    const relay = () => {
      const relayed = request(
        {
          hostname: target.hostname,
          port: target.port,
          path: req.url,
          method: req.method,
          headers: req.headers,
        },
        reply => {
          res.writeHead(reply.statusCode ?? 502, reply.headers);
          reply.pipe(res);
        },
      );
      relayed.on('error', () => {
        res.writeHead(502);
        res.end();
      });
      req.pipe(relayed);
    };
    if ((req.headers.accept ?? '').includes('text/html')) setTimeout(relay, delayMs);
    else relay();
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address() as AddressInfo;
  return {
    url: `http://127.0.0.1:${port}`,
    close: () => new Promise(resolve => server.close(() => resolve())),
  };
}
