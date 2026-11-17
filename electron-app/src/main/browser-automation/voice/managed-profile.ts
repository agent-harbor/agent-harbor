/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The managed Agent Browser Profile a voice run uses: the same profiles `ah
 * ask --browser-profile <name>` (and the ask config's `browser_profile`)
 * uses, resolved the way the product resolves them
 * (specs/Agent-Browsers/Agent-Browser-Profiles.md):
 *
 * - the base directory is `AGENT_BROWSER_PROFILES_DIR` (absolute) or the
 *   platform default (`resolve_base_dir` in
 *   crates/agent-browser-profiles/src/lib.rs);
 * - the name follows `PROFILE_NAME_PATTERN` of the same crate (a test there
 *   keeps this copy identical), default `AGENT_BROWSER_PROFILE` or "default"
 *   (`resolve_profile_name`);
 * - the Chromium data is `<profile>/browsers/chromium`
 *   (`managed_chromium_user_data_dir` in crates/ah-cli/src/browser_engine.rs),
 *   and the session store inside it is the one `ah ask`'s automation engine
 *   uses: the directory itself (the Electron session store, which the status
 *   check, the session import and the vault restore write) unless only its
 *   `Default/` has cookies (../managed-session-store.ts, the rule
 *   automation-rpc.ts `resolveElectronSessionProfilePath` applies). A voice
 *   run's Chromium is given a temporary user data directory whose `Default/`
 *   profile is a copy of that store ({@link copyManagedSessionStore});
 *   pointing Chromium at `<profile>/browsers/chromium` itself would read
 *   `Default/`, which the engine may not use (on m4 on 2026-11-03 it held
 *   a ChatGPT session two weeks older than the engine's store);
 * - a service counts as available when the profile's `metadata.json` has a
 *   login expectation or an authenticated origin for it, as `ah ask`'s
 *   provider discovery decides (crates/ah-cli/src/provider_discovery.rs;
 *   discovery's cookie-store check is replaced here by the live login check
 *   the driver runs on the page, adapters' `verifyLogin`).
 *
 * Resolution is read-only: nothing here creates, repairs or re-permissions a
 * profile; the cookie databases are counted on copies, and the voice driver
 * always runs on a copy, so a voice run never writes to the managed original.
 *
 * Session acquisition is not repeated here. When a profile is not signed in,
 * the product's own path restores it: `ah ask --service <s> --browser-profile
 * <name>` runs the status check, the best-effort session import and (unless
 * `--non-interactive`) the interactive login (crates/ah-cli/src/
 * login_acquisition). The voice backend only reports `not_authenticated` and
 * names that command.
 */

import { execFileSync } from 'child_process';
import { findExecutable } from './executable-path.js';
import {
  copyFileSync,
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
} from 'fs';
import { homedir, tmpdir } from 'os';
import { basename, isAbsolute, join, relative, resolve } from 'path';
import {
  type ManagedSessionStore,
  chooseManagedSessionStore,
  managedStoreCookieDbPath,
} from '../managed-session-store.js';
import { loadProfileSitePolicy } from '../site-modes.js';

/** Environment variable overriding the profiles base directory (absolute). */
export const AGENT_BROWSER_PROFILES_DIR_ENV = 'AGENT_BROWSER_PROFILES_DIR';
/** Environment variable overriding the default profile name. */
export const AGENT_BROWSER_PROFILE_ENV = 'AGENT_BROWSER_PROFILE';

/**
 * The origin whose login expectation makes a service available in a profile
 * (`ChatService::expected_origin` in crates/ah-cli/src/cloud_coding.rs).
 */
export const SERVICE_ORIGINS: Readonly<Record<string, string>> = {
  chatgpt: 'chatgpt.com',
  gemini: 'gemini.google.com',
  grok: 'grok.com',
};

/**
 * Whether `name` is a valid profile name: the grammar `ah browser-profiles
 * create` accepts (owned by `PROFILE_NAME_PATTERN` in
 * crates/agent-browser-profiles/src/lib.rs), and never `..`.
 */
export function isValidProfileName(name: string): boolean {
  return /^[a-z0-9][a-z0-9-_@.]{0,62}$/.test(name) && !name.includes('..');
}

/** The profiles base directory (`resolve_base_dir`). */
export function agentBrowserProfilesBaseDir(env: NodeJS.ProcessEnv = process.env): string {
  const override = env[AGENT_BROWSER_PROFILES_DIR_ENV];
  if (override !== undefined && override !== '') {
    if (!isAbsolute(override)) {
      throw new Error(`${AGENT_BROWSER_PROFILES_DIR_ENV} must be an absolute path`);
    }
    return resolve(override);
  }
  const home = env.HOME || homedir();
  if (process.platform === 'darwin') {
    return join(home, 'Library', 'Application Support', 'agent-browser-profiles');
  }
  if (process.platform === 'win32') {
    if (!env.APPDATA) throw new Error('APPDATA is not set');
    return join(env.APPDATA, 'agent-browser-profiles');
  }
  return join(env.XDG_DATA_HOME || join(home, '.local', 'share'), 'agent-browser-profiles');
}

/** A resolved managed profile (paths only; nothing is read from the browser data). */
export interface ManagedProfile {
  /** The profile's name. */
  name: string;
  /** `<base>/<name>`. */
  root: string;
  /** `<base>/<name>/browsers/chromium`, the Chromium `--user-data-dir`. */
  chromiumUserDataDir: string;
  /** The service the profile was resolved for. */
  service: string;
}

/** A profile that cannot be used for `service` without a (re)login. */
export class ManagedProfileNotAuthenticated extends Error {
  constructor(
    readonly service: string,
    readonly profileName: string,
    detail: string,
  ) {
    super(
      `not_authenticated: ${service} in managed profile "${profileName}": ${detail}. ` +
        `Restore it with the product's acquisition path: ` +
        `ah ask --service ${service} --browser-profile ${profileName} "<question>" ` +
        `(status check, best-effort session import, then interactive login unless --non-interactive)`,
    );
    this.name = 'ManagedProfileNotAuthenticated';
  }
}

/** Refuse a path that is a symbolic link or leaves `base` (the product's own rule). */
function assertInside(base: string, path: string, label: string): void {
  if (lstatSync(path).isSymbolicLink()) {
    throw new Error(`${label} must not be a symbolic link: ${path}`);
  }
  const rel = relative(realpathSync(base), realpathSync(path));
  if (rel === '' || rel.startsWith('..') || isAbsolute(rel)) {
    throw new Error(`${label} must stay inside ${base}`);
  }
}

/**
 * Refuse a profile whose per-site modes (BRW-AREQ3, `siteModes` in its
 * metadata.json) restrict any site, or cannot be read. A voice turn is
 * agent-driven, and the real Chromium it launches cannot enforce the modes
 * (only the Electron automation browser does;
 * specs/Browser-Automation/Browser-Command.md § Site modes).
 *
 * @throws Error starting with `SITE_MODE_REFUSED:`
 */
export function refuseRestrictedProfileForRealChromium(profileRoot: string): void {
  let restricted: boolean;
  try {
    restricted = loadProfileSitePolicy(profileRoot) !== undefined;
  } catch (error) {
    throw new Error(`SITE_MODE_REFUSED: ${(error as Error).message}`);
  }
  if (restricted) {
    throw new Error(
      `SITE_MODE_REFUSED: the browser profile at ${profileRoot} restricts sites (siteModes), which the real-Chromium voice browser cannot enforce`,
    );
  }
}

/**
 * Resolve managed profile `name` (default: `AGENT_BROWSER_PROFILE`, else
 * "default") for `service`, read-only.
 *
 * @throws Error for an invalid name, a missing profile or Chromium directory,
 *   or a symbolic link; {@link ManagedProfileNotAuthenticated} when the
 *   profile has no login expectation for the service's origin
 */
export function resolveManagedProfile(
  service: string,
  name?: string,
  env: NodeJS.ProcessEnv = process.env,
): ManagedProfile {
  const origin = SERVICE_ORIGINS[service];
  if (!origin) throw new Error(`no managed-profile login for service "${service}"`);
  const profileName = name || env[AGENT_BROWSER_PROFILE_ENV] || 'default';
  if (!isValidProfileName(profileName)) {
    throw new Error(`invalid browser profile name "${profileName}"`);
  }
  const base = agentBrowserProfilesBaseDir(env);
  const root = join(base, profileName);
  if (!existsSync(root)) {
    throw new Error(
      `browser profile "${profileName}" not found at ${root} (create it with ` +
        `\`ah browser-profiles create ${profileName}\`)`,
    );
  }
  assertInside(base, root, 'the profile directory');
  refuseRestrictedProfileForRealChromium(root);
  const chromiumUserDataDir = join(root, 'browsers', 'chromium');
  if (!existsSync(chromiumUserDataDir)) {
    throw new ManagedProfileNotAuthenticated(
      service,
      profileName,
      `the profile has no Chromium data (${chromiumUserDataDir})`,
    );
  }
  assertInside(root, join(root, 'browsers'), 'browsers/');
  assertInside(root, chromiumUserDataDir, 'browsers/chromium');

  // Only the origins are read; the account names beside them are not.
  const origins: string[] = [];
  const metadataPath = join(root, 'metadata.json');
  try {
    const metadata = JSON.parse(readFileSync(metadataPath, 'utf-8')) as {
      loginExpectations?: Array<{ origins?: unknown }>;
      authenticatedOrigins?: Record<string, unknown>;
    };
    for (const e of Array.isArray(metadata.loginExpectations) ? metadata.loginExpectations : []) {
      if (Array.isArray(e?.origins)) origins.push(...e.origins.filter(o => typeof o === 'string'));
    }
    if (metadata.authenticatedOrigins && typeof metadata.authenticatedOrigins === 'object') {
      origins.push(...Object.keys(metadata.authenticatedOrigins));
    }
  } catch (err) {
    throw new Error(`cannot read ${metadataPath}: ${(err as Error).message}`);
  }
  if (!origins.some(o => o.includes(origin))) {
    throw new ManagedProfileNotAuthenticated(
      service,
      profileName,
      `metadata.json has no login expectation or authenticated origin for ${origin}`,
    );
  }
  return { name: profileName, root, chromiumUserDataDir, service };
}

/**
 * Entries of a store that are never copied: a running instance's lock,
 * socket and port files (as profile-copy.ts), the caches a browser rebuilds,
 * and, in the root store, the nested `Default/` profile (the other store).
 */
const SKIPPED_STORE_ENTRIES = new Set([
  'SingletonCookie',
  'SingletonLock',
  'SingletonSocket',
  'lockfile',
  'DevToolsActivePort',
  'Cache',
  'Code Cache',
  'GPUCache',
  'GPUPersistentCache',
  'GrShaderCache',
  'GraphiteDawnCache',
  'DawnGraphiteCache',
  'DawnWebGPUCache',
  'ShaderCache',
  'component_crx_cache',
  'extensions_crx_cache',
  'BrowserMetrics-spare.pma',
]);

/** A temporary Chromium user data directory holding a copy of a managed session store. */
export interface ManagedSessionCopy {
  /** The temporary `--user-data-dir`; its `Default/` is the copied store. The caller deletes it. */
  userDataDir: string;
  /** Which store of the profile was copied. */
  store: ManagedSessionStore;
  /** The managed original that was copied (read only). */
  storeDir: string;
}

/** Rows of a copied cookie database's `cookies` table, or null when it cannot be read. */
function countCookieRows(dbPath: string): number | null {
  if (!existsSync(dbPath)) return null;
  // By absolute path: a bare name makes libuv try PATH entry by entry, which
  // in the dev shell on a loaded m4 alone outlasted the 5 s timeout
  // (executable-path.ts).
  const sqlite3 = findExecutable('sqlite3');
  if (!sqlite3) return null;
  try {
    const out = execFileSync(sqlite3, ['-readonly', dbPath, 'SELECT COUNT(*) FROM cookies'], {
      encoding: 'utf8',
      timeout: 5000,
    }).trim();
    const n = Number(out);
    return Number.isInteger(n) ? n : null;
  } catch {
    return null;
  }
}

/** Copy a cookie database (and its journal or WAL files) into `dir`; returns the copy's path. */
function copyCookieDb(dbPath: string, dir: string): string {
  mkdirSync(dir, { recursive: true });
  const target = join(dir, basename(dbPath));
  if (!existsSync(dbPath)) return target;
  copyFileSync(dbPath, target);
  for (const suffix of ['-journal', '-wal', '-shm']) {
    if (existsSync(dbPath + suffix)) copyFileSync(dbPath + suffix, target + suffix);
  }
  return target;
}

/**
 * Copy the session store `ah ask`'s automation engine uses (module
 * documentation) into a new temporary Chromium user data directory, as its
 * `Default/` profile, with the profile's `Local State`. The store is chosen
 * from cookie row counts taken on copies of the two cookie databases, so the
 * managed original is only read.
 *
 * @throws Error when a copy fails (the partial copy is removed)
 */
export function copyManagedSessionStore(
  profile: ManagedProfile,
  prefix = 'ah-voice-profile-',
): ManagedSessionCopy {
  const chromium = profile.chromiumUserDataDir;
  const userDataDir = mkdtempSync(join(tmpdir(), prefix));
  try {
    const probeDir = join(userDataDir, '.store-probe');
    const rootRows = countCookieRows(
      copyCookieDb(managedStoreCookieDbPath(chromium), join(probeDir, 'root')),
    );
    const defaultDir = join(chromium, 'Default');
    const defaultRows = existsSync(defaultDir)
      ? countCookieRows(
          copyCookieDb(managedStoreCookieDbPath(defaultDir), join(probeDir, 'default')),
        )
      : null;
    rmSync(probeDir, { recursive: true, force: true });
    const store = chooseManagedSessionStore(defaultRows, rootRows);
    const storeDir = store === 'root' ? chromium : defaultDir;
    if (store === 'default') assertInside(chromium, defaultDir, 'browsers/chromium/Default');
    cpSync(storeDir, join(userDataDir, 'Default'), {
      recursive: true,
      filter: source => {
        const rel = relative(storeDir, source);
        if (rel === '') return true;
        const top = rel.split(/[\\/]/)[0];
        if (store === 'root' && top === 'Default') return false;
        return (
          !SKIPPED_STORE_ENTRIES.has(basename(source)) && !basename(source).startsWith('Singleton')
        );
      },
    });
    const localState = join(chromium, 'Local State');
    if (existsSync(localState)) copyFileSync(localState, join(userDataDir, 'Local State'));
    return { userDataDir, store, storeDir };
  } catch (err) {
    rmSync(userDataDir, { recursive: true, force: true });
    throw err;
  }
}
