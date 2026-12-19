// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The plugin host's state root and the per-(tenant, plugin) directories under
 * it: a plugin's private `storage` directory (PF-AREQ7) and the host-owned
 * `timeseries` directory (PF-AREQ6). specs/Plugin-Framework.md § Plugin
 * storage, § Time series.
 *
 * Layout (a contract: an Extension's own tools compute the same paths):
 *
 *   <root>/tenants/<tenant>/plugins/<plugin>/storage/      the plugin's own
 *   <root>/tenants/<tenant>/plugins/<plugin>/timeseries/   the host's series
 *
 * Every id is one percent-encoded path segment with `.` encoded too, so no
 * tenant or plugin id (`..`, `a/b`, an empty string) can name a directory
 * outside its own.
 */

import { mkdirSync } from 'node:fs';
import { homedir } from 'node:os';
import { isAbsolute, join } from 'node:path';

/** The environment variable naming the plugin host's state root. */
export const STATE_DIR_ENV = 'AH_PLUGIN_HOST_STATE_DIR';

/**
 * The plugin host's state root: `AH_PLUGIN_HOST_STATE_DIR` when set to an
 * absolute path, else `$XDG_STATE_HOME/agent-harbor/plugin-host` (an absolute
 * `XDG_STATE_HOME` only, as the XDG Base Directory specification requires:
 * https://specifications.freedesktop.org/basedir-spec/latest/), else
 * `~/.local/state/agent-harbor/plugin-host`. `null` when none can be formed (no
 * home directory), so the host answers the storage capabilities `unavailable`.
 *
 * @param env the host's environment
 * @param home the home directory (injectable for tests)
 */
export function resolveStateRoot(
  env: Record<string, string | undefined> = process.env,
  home: () => string = homedir,
): string | null {
  const explicit = env[STATE_DIR_ENV];
  if (explicit !== undefined && explicit !== '') {
    return isAbsolute(explicit) ? explicit : null;
  }
  const xdg = env['XDG_STATE_HOME'];
  if (xdg !== undefined && isAbsolute(xdg)) return join(xdg, 'agent-harbor', 'plugin-host');
  let h: string;
  try {
    h = home();
  } catch {
    return null;
  }
  return h && isAbsolute(h) ? join(h, '.local', 'state', 'agent-harbor', 'plugin-host') : null;
}

/**
 * One id as a single safe path segment: percent-encoded (RFC 3986 § 2.1), with
 * the unreserved characters `.`, `!`, `~`, `*`, `'`, `(` and `)` that
 * `encodeURIComponent` leaves alone encoded too, so `.` and `..` cannot occur.
 * The empty id becomes `%00`, a segment no real id produces.
 */
export function pathSegment(id: string): string {
  if (id === '') return '%00';
  return encodeURIComponent(id).replace(
    /[.!~*'()]/g,
    c => `%${c.charCodeAt(0).toString(16).toUpperCase().padStart(2, '0')}`,
  );
}

/** The directory holding everything of one plugin for one tenant. */
export function pluginStateDir(root: string, tenant: string, plugin: string): string {
  return join(root, 'tenants', pathSegment(tenant), 'plugins', pathSegment(plugin));
}

/** A plugin's private `storage` directory for one tenant (not created). */
export function storageDirPath(root: string, tenant: string, plugin: string): string {
  return join(pluginStateDir(root, tenant, plugin), 'storage');
}

/** The host-owned directory of a plugin's series for one tenant (not created). */
export function timeseriesDirPath(root: string, tenant: string, plugin: string): string {
  return join(pluginStateDir(root, tenant, plugin), 'timeseries');
}

/**
 * Create (if needed) and return a plugin's private storage directory, mode
 * 0700 so only the host's user reaches it. Throws on a filesystem failure.
 */
export function ensureStorageDir(root: string, tenant: string, plugin: string): string {
  const dir = storageDirPath(root, tenant, plugin);
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  return dir;
}
