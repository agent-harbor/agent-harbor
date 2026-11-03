/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Which directory of a managed Agent Browser Profile's Chromium data holds
 * the session store the product's automation engine uses.
 *
 * `<profile>/browsers/chromium` can hold two Chromium-family stores:
 *
 * - the directory itself, the store of the Electron automation session
 *   (`session.fromPath(<profile>/browsers/chromium)`; Electron keeps a
 *   session's cookies, local storage and IndexedDB directly in the session
 *   path), which `ah ask`'s status check, the session import
 *   (crates/ah-cli/src/login_acquisition/import.rs) and the vault restore
 *   write;
 * - its `Default/` directory, the profile a standalone Chromium started with
 *   `--user-data-dir=<profile>/browsers/chromium` reads and writes.
 *
 * The automation engine (automation-rpc.ts `resolveElectronSessionProfilePath`)
 * uses `Default/` only when `Default/` has cookies and the directory itself
 * has none; otherwise the directory itself. This module holds that rule
 * without Electron, so the browser voice backend (voice/managed-profile.ts)
 * resolves the same store as the engine instead of guessing a path.
 */

import { existsSync } from 'fs';
import { join } from 'path';

/** The store the engine uses: the Chromium directory itself, or its `Default/`. */
export type ManagedSessionStore = 'root' | 'default';

/**
 * The engine's choice between the two stores, from their cookie row counts
 * (`null`: no readable cookie database).
 */
export function chooseManagedSessionStore(
  defaultCookieRows: number | null,
  rootCookieRows: number | null,
): ManagedSessionStore {
  if (defaultCookieRows === null || defaultCookieRows <= 0) return 'root';
  if (rootCookieRows === null || rootCookieRows <= 0) return 'default';
  return 'root';
}

/**
 * The cookie database of a Chromium-family store directory: `Network/Cookies`
 * when present (Chromium 96+), else `Cookies` (automation-rpc.ts
 * `resolveManagedChromiumCookieDbPath`, without its permission repairs).
 * The path may not exist.
 */
export function managedStoreCookieDbPath(storeDir: string): string {
  const network = join(storeDir, 'Network', 'Cookies');
  return existsSync(network) ? network : join(storeDir, 'Cookies');
}
