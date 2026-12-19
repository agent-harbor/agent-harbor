/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A hub that requires sign-in, for the sign-in browser tests: a real
 * `ah server start` of its own (`../shf-m14/fleet-harness.ts`, isolated
 * `AH_HOME`, loopback ports, an API key so REST authentication is on) with its
 * WebUI password set by the real `ah server set-password`. Nothing here talks
 * to a fleet hub.
 */

import * as fs from 'node:fs';
import * as path from 'node:path';

import { type Hub, TestLog, runAh, startHub } from '../shf-m14/fleet-harness';
import { UNTRUSTWORTHY_HUB_NAME } from './untrustworthy-origin';

/** An invented password; it guards a hub that lives only for one test. */
export const HUB_PASSWORD = 'sign-in-e2e-invented-password';

/** Start a hub under `root` and set its WebUI password. */
export async function startSignInHub(root: string, log: TestLog): Promise<Hub> {
  // The hub answers the name the plain-HTTP test reaches it under: a
  // single-user hub refuses a host it does not answer to (SEC-858;
  // specs/REST-Service/API.md § Security and Tenancy).
  const hub = await startHub(root, log, { AH_DAEMON_ALLOWED_HOSTS: UNTRUSTWORTHY_HUB_NAME });
  const passwordFile = path.join(root, 'webui-password.txt');
  fs.writeFileSync(passwordFile, `${HUB_PASSWORD}\n`, { mode: 0o600 });
  await runAh(
    'set-password',
    ['server', 'set-password', '--password-file', passwordFile],
    {
      AH_HOME: hub.home,
      HOME: hub.home,
      AH_DAEMON_DB_PATH: path.join(hub.home, 'daemon.sqlite'),
    },
    log,
  );
  fs.rmSync(passwordFile, { force: true });
  return hub;
}
