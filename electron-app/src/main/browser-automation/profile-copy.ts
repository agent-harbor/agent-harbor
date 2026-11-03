/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Copy a Chromium profile into a temporary directory, so an automation run
 * neither collides with the profile's singleton lock (the profile may be open
 * in another browser) nor modifies the original. Used by the live adapter
 * tests and the browser voice backend's driver.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';

/** Profile entries that belong to a running browser instance, not to the profile. */
const INSTANCE_ENTRIES = new Set([
  'SingletonCookie',
  'SingletonLock',
  'SingletonSocket',
  'lockfile',
  'DevToolsActivePort',
]);

/**
 * Copy `sourceProfilePath` into a new temporary directory (prefix `prefix`)
 * without the running instance's lock and socket entries.
 *
 * @returns the absolute path of the copy; the caller deletes it
 */
export function createIsolatedProfileCopy(
  sourceProfilePath: string,
  prefix = 'agent-harbor-live-profile-',
): string {
  const tempProfilePath = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  fs.cpSync(sourceProfilePath, tempProfilePath, {
    recursive: true,
    filter: sourcePath => {
      const entryName = path.basename(sourcePath);
      return !INSTANCE_ENTRIES.has(entryName) && !entryName.startsWith('Singleton');
    },
  });
  return tempProfilePath;
}
