/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E helpers for the account limits page on the hub view
 * (Account-Limits-Dashboard AL41; spec § WebUI dashboard, "The view line").
 *
 * From AL40 a device daemon relays its account limits reads to the hub its
 * user configuration names, and serves its own store, marked, when the hub
 * cannot be read. The harness (`start-servers.sh`) starts the page's mock
 * daemon with `--account-limits-hub-config <file>`: until the file exists the
 * daemon has no hub, as a daemon without a `sync-server` has none. These
 * helpers give it one:
 *
 * - {@link startHub} runs a second `mock_server` process, which relays
 *   nothing and is therefore a hub (the same `ah-rest-server` code, its real
 *   account limits handlers and database), requiring the daemon's named API
 *   key as a hub does. It can be stopped (killed, as a hub that goes away)
 *   and started again on the same port.
 * - {@link connectDaemonToHub} writes the daemon's hub file (the catalog
 *   name, the hub's URL and the daemon's key), and
 *   {@link disconnectDaemonFromHub} removes it.
 *
 * Every name and key here is an invented fixture. The key is written to a
 * private temporary file, never put on a command line or logged.
 */

import { spawn, type ChildProcess } from 'node:child_process';
import { createWriteStream } from 'node:fs';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';

/** `PORT_ANNOUNCEMENT_PREFIX` of `crates/ah-rest-server/src/server.rs`. */
const PORT_ANNOUNCEMENT_PREFIX = '[ah-rest-server] Server listening on port ';

/** How long a hub may take to announce its port. */
const HUB_START_TIMEOUT_MS = 60_000;

/** The harness's environment for the hub view, or an error naming what is missing. */
export function hubHarness(): { mockServerBin: string; hubConfig: string } {
  const mockServerBin = process.env.AH_E2E_MOCK_SERVER_BIN;
  const hubConfig = process.env.AH_E2E_ACCOUNT_LIMITS_HUB_CONFIG;
  if (!mockServerBin || !hubConfig) {
    throw new Error(
      'the hub-view e2e needs AH_E2E_MOCK_SERVER_BIN and AH_E2E_ACCOUNT_LIMITS_HUB_CONFIG; ' +
        'run it through webui/e2e-tests/start-servers.sh (just webui-test)',
    );
  }
  return { mockServerBin, hubConfig };
}

/** A running hub process. */
export interface HubProcess {
  /** `http://127.0.0.1:<port>`. */
  url: string;
  port: number;
  /** Kill it (SIGKILL: a hub that goes away answers nothing more) and wait for its exit. */
  stop(): Promise<void>;
}

/** The daemon's API key on the hub, and where the hub reads it. */
export interface HubKey {
  /** The catalog-style key name. */
  name: string;
  key: string;
  /** The private directory holding the key file; removed by {@link removeHubKey}. */
  dir: string;
  file: string;
}

/** Write an invented API key for the daemon to a private file the hub reads. */
export async function createHubKey(name: string, key: string): Promise<HubKey> {
  const dir = await mkdtemp(join(tmpdir(), 'ah-al41-hub-'));
  const file = join(dir, 'named-api-keys.json');
  await writeFile(file, JSON.stringify({ [name]: key }), { mode: 0o600 });
  return { name, key, dir, file };
}

export async function removeHubKey(key: HubKey): Promise<void> {
  await rm(key.dir, { recursive: true, force: true });
}

/**
 * Start a hub on `port` (0: a free one), requiring `key`. Resolves once it
 * announced its port; its output goes to `logFile`.
 */
export async function startHub(key: HubKey, port: number, logFile: string): Promise<HubProcess> {
  const { mockServerBin } = hubHarness();
  const child: ChildProcess = spawn(
    mockServerBin,
    [
      '--bind',
      `127.0.0.1:${port}`,
      '--log-level',
      'info',
      '--no-default-scenarios',
      '--named-api-keys-file',
      key.file,
    ],
    {
      stdio: ['ignore', 'pipe', 'pipe'],
      // A home of its own (the key's private directory), as start-servers.sh
      // gives the page's mock: the hub writes no file of the developer's.
      env: {
        ...process.env,
        HOME: key.dir,
        AH_HOME: join(key.dir, 'ah-home'),
        XDG_CONFIG_HOME: join(key.dir, 'config'),
      },
    },
  );
  const log = createWriteStream(logFile, { flags: 'a' });
  child.stderr?.pipe(log);
  const exited = new Promise<void>(resolve => child.once('exit', () => resolve()));
  const bound = await new Promise<number>((resolve, reject) => {
    const timer = setTimeout(() => {
      child.kill('SIGKILL');
      reject(new Error(`the hub did not announce its port within ${HUB_START_TIMEOUT_MS} ms`));
    }, HUB_START_TIMEOUT_MS);
    child.once('exit', code => {
      clearTimeout(timer);
      reject(new Error(`the hub exited (${code}) before announcing its port; see ${logFile}`));
    });
    const lines = createInterface({ input: child.stdout! });
    lines.on('line', line => {
      log.write(`${line}\n`);
      const at = line.indexOf(PORT_ANNOUNCEMENT_PREFIX);
      if (at < 0) return;
      const announced = Number.parseInt(line.slice(at + PORT_ANNOUNCEMENT_PREFIX.length), 10);
      if (Number.isInteger(announced) && announced > 0) {
        clearTimeout(timer);
        resolve(announced);
      }
    });
  });
  return {
    url: `http://127.0.0.1:${bound}`,
    port: bound,
    stop: async () => {
      if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
      await exited;
      log.end();
    },
  };
}

/**
 * Give the page's mock daemon a hub: the catalog name `name` at `hub`, read
 * with `key`, within `hubTimeoutMs` (the setting's 1 s minimum keeps the
 * fallback quick).
 */
export async function connectDaemonToHub(
  name: string,
  hub: HubProcess,
  key: HubKey,
  hubTimeoutMs = 1_000,
): Promise<void> {
  const { hubConfig } = hubHarness();
  await writeFile(
    hubConfig,
    JSON.stringify({ name, url: hub.url, api_key: key.key, hub_timeout_ms: hubTimeoutMs }),
    { mode: 0o600 },
  );
}

/** Take the daemon's hub away again (`local_only`), for the specs that follow. */
export async function disconnectDaemonFromHub(): Promise<void> {
  await rm(hubHarness().hubConfig, { force: true });
}
