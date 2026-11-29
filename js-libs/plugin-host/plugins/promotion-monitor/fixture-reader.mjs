// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The capture clock for the live tests (no network): when the plugin host's
 * environment sets `AH_PLUGIN_HTTP_FIXTURES` to a directory holding
 * `promotion-monitor.json` (`{ "clock": "<ISO time>" }`), the monitor
 * classifies at that time instead of the wall clock, so the recorded facts
 * give the phases they had when they were captured. The variable belongs to
 * whoever starts the host (a test, never a tenant).
 *
 * The recorded facts themselves are no longer read here: since the monitor
 * reads the forge through `forge.provider@1.1` (PMON-M4), the recording sits
 * behind the provider boundary. The same directory's `core-github.json` makes
 * the host offer a recorded `core:github` (`js-libs/plugin-host/src/core-services.ts`),
 * and the monitor reads it as it reads the server's provider.
 */

import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

/** The environment variable naming the recordings directory. */
export const FIXTURES_ENV = 'AH_PLUGIN_HTTP_FIXTURES';

/** The file in that directory that holds the monitor's capture clock. */
export const RECORDING_FILE = 'promotion-monitor.json';

/**
 * The capture clock the host's environment selects (ms since the epoch), or
 * null when it selects none.
 *
 * @param {Record<string, string | undefined>} [env]
 * @returns {number | null}
 */
export function recordedClockMs(env = process.env) {
  const dir = env[FIXTURES_ENV];
  if (!dir) return null;
  const file = join(dir, RECORDING_FILE);
  if (!existsSync(file)) return null;
  const clockMs = Date.parse(JSON.parse(readFileSync(file, 'utf8'))?.clock);
  if (!Number.isFinite(clockMs)) throw new Error(`promotion-monitor: ${file} has no valid "clock"`);
  return clockMs;
}
