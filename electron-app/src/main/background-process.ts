/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The resident Tier-1 launcher (`ah-background`) owns the Agent Harbor tray icon,
 * the launcher hotkeys and voice entry (specs/Auto-Daemonization.md § "Tier
 * 1"). This app therefore creates no tray of its own: it makes sure Tier 1 is
 * registered to start at login and is running, so there is always exactly one
 * tray icon whether or not the app is open (specs/Agent-Harbor-GUI.md §
 * "Native OS Integration").
 *
 * Starting Tier 1 when it already runs is harmless: it holds an instance lock
 * and a second copy exits immediately.
 */

import { app } from 'electron';
import { execFile, spawn } from 'child_process';
import { existsSync } from 'fs';
import { join } from 'path';

type Logger = Pick<Console, 'log' | 'warn' | 'error'>;

/**
 * Resolve the `ah-background` binary.
 *
 * Packaged apps ship it next to `ah` in `resources/cli/`, except on macOS,
 * where it runs from its own bundle, `Contents/Library/LoginItems/Agent Harbor
 * Launcher.app` (build-resources/afterPack.cjs). During development
 * `AH_BACKGROUND_BIN` overrides, then the cargo target directory is searched.
 */
export function getBackgroundProcessBinaryPath(): string | null {
  const binaryName = process.platform === 'win32' ? 'ah-background.exe' : 'ah-background';
  if (app.isPackaged) {
    if (process.platform === 'darwin') {
      return join(
        process.resourcesPath,
        '..',
        'Library',
        'LoginItems',
        'Agent Harbor Background Process.app',
        'Contents',
        'MacOS',
        binaryName,
      );
    }
    return join(process.resourcesPath, 'cli', binaryName);
  }
  if (process.env.AH_BACKGROUND_BIN) {
    return process.env.AH_BACKGROUND_BIN;
  }
  const targetDir =
    process.env['CARGO_TARGET_DIR'] ?? join(__dirname, '..', '..', '..', '..', 'target');
  for (const candidate of [
    join(targetDir, 'release', binaryName),
    join(targetDir, 'debug', binaryName),
  ]) {
    if (existsSync(candidate)) return candidate;
  }
  return null;
}

export interface EnsureBackgroundProcessOptions {
  /** The `ah` CLI Tier 1 hands voice prompts and daemon spawns to. */
  ahBinary: string;
  /**
   * This app's executable, which Tier 1 starts for its "Open Agent Harbor"
   * menu item on Linux and Windows (macOS opens the bundle by id). Tier 1
   * remembers it for the launches it does at login.
   */
  appBinary?: string;
  /**
   * Register Tier 1 to start at login. Only a packaged app does this: a
   * development build must not point the user's login items at a cargo
   * target directory.
   */
  registerAutostart: boolean;
  binaryPath?: string | null;
  spawnImpl?: typeof spawn;
  execFileImpl?: typeof execFile;
  logger?: Logger;
}

/** Register Tier 1 for login (when asked) and start it if it is not running. */
export function ensureBackgroundProcessRunning(options: EnsureBackgroundProcessOptions): void {
  const logger = options.logger ?? console;
  const binary =
    options.binaryPath === undefined ? getBackgroundProcessBinaryPath() : options.binaryPath;
  if (!binary || !existsSync(binary)) {
    logger.warn(
      '[background] ah-background not found; the tray icon and launcher hotkeys are unavailable',
    );
    return;
  }
  const env: NodeJS.ProcessEnv = { ...process.env, AH_BACKGROUND_AH_BIN: options.ahBinary };
  if (options.appBinary) env['AH_BACKGROUND_APP_BIN'] = options.appBinary;

  if (options.registerAutostart) {
    // Idempotent: reports "unchanged" when the login item already points here.
    (options.execFileImpl ?? execFile)(
      binary,
      ['install', '--binary', binary],
      { env },
      (error, stdout, stderr) => {
        if (error) {
          logger.warn('[background] could not register ah-background to start at login:', error);
        } else {
          logger.log(`[background] ${`${stdout}${stderr}`.trim()}`);
        }
      },
    );
  }

  const child = (options.spawnImpl ?? spawn)(binary, [], {
    detached: true,
    stdio: 'ignore',
    env,
  });
  child.on('error', error => logger.warn('[background] could not start ah-background:', error));
  child.unref();
}
