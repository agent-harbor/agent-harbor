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
 * and a second copy exits immediately, with code 0.
 *
 * A packaged app also watches the copy it starts and reports a missing binary,
 * a failed start or an unexpected exit to the user
 * (specs/Agent-Harbor-GUI.md § "Background Process Problems"; the record, the
 * notification and the status dialog are in `background-process-status.ts`).
 * It never restarts the process: each app launch makes one attempt.
 */

import { app } from 'electron';
import { execFile, spawn, type ChildProcess, type StdioOptions } from 'child_process';
import { accessSync, closeSync, constants, existsSync } from 'fs';
import { delimiter, dirname, isAbsolute, join } from 'path';
import {
  createBackgroundProcessStatus,
  openBackgroundProcessLog,
  type BackgroundProcessOutput,
  type BackgroundProcessStatus,
  type BackgroundProcessStatusDependencies,
} from './background-process-status';

type Logger = Pick<Console, 'log' | 'warn' | 'error'>;

/**
 * How long after its `spawn` event the child must survive for its start to
 * count as healthy: the same window the GUI gives the WebUI subprocess
 * (specs/Agent-Harbor-GUI.md § "Error Recovery and Restart").
 */
export const BACKGROUND_PROCESS_STARTUP_WINDOW_MS = 10_000;

/** What decides where the binary is. Injectable so tests can build fake layouts. */
export interface BackgroundProcessLayout {
  isPackaged: boolean;
  platform: NodeJS.Platform;
  /** `process.resourcesPath`: `<app>/Contents/Resources` on macOS. */
  resourcesPath: string;
}

/** This process's layout. */
export function currentBackgroundProcessLayout(): BackgroundProcessLayout {
  return {
    isPackaged: app.isPackaged,
    platform: process.platform,
    resourcesPath: process.resourcesPath,
  };
}

/**
 * The `ah-background` installed beside the selected `ah` CLI on Linux, which
 * is where the Nix Linux packages put it (nix/linux-background.nix); they ship
 * no GUI of their own, so a GUI run against them is unpackaged.
 *
 * `getAhBinaryPath` returns either an absolute CLI path or the bare PATH
 * fallback `ah`. Only the fallback permits searching PATH, and then only the
 * directory of the first executable `ah`: the helper must belong to the CLI
 * the GUI uses, never to another installation later on PATH.
 */
function installedLinuxBackground(
  platform: NodeJS.Platform,
  ahBinary: string | undefined,
): string | null {
  if (platform !== 'linux' || !ahBinary) return null;
  const directories = isAbsolute(ahBinary)
    ? [dirname(ahBinary)]
    : ahBinary === 'ah'
      ? (process.env['PATH'] ?? '').split(delimiter).filter(isAbsolute)
      : [];
  for (const directory of directories) {
    try {
      accessSync(join(directory, 'ah'), constants.X_OK);
    } catch {
      continue;
    }
    const helper = join(directory, 'ah-background');
    try {
      accessSync(helper, constants.X_OK);
      return helper;
    } catch {
      // This is the selected `ah`; do not substitute a later PATH installation.
      return null;
    }
  }
  return null;
}

/**
 * Resolve the `ah-background` binary.
 *
 * Packaged apps ship it next to `ah` in `resources/cli/`, except on macOS,
 * where it runs from its own bundle, `Contents/Library/LoginItems/Agent Harbor
 * Background Process.app` (build-resources/afterPack.cjs and, for the
 * Nix-built app, nix/macos-app.nix). During development `AH_BACKGROUND_BIN`
 * overrides, then the cargo target directory is searched. After that, a
 * native Linux installation resolves beside `ahBinary`, the selected CLI,
 * including the first executable `ah` on PATH when the CLI resolver uses that
 * fallback.
 */
export function getBackgroundProcessBinaryPath(
  layout: BackgroundProcessLayout = currentBackgroundProcessLayout(),
  ahBinary?: string,
): string | null {
  const binaryName = layout.platform === 'win32' ? 'ah-background.exe' : 'ah-background';
  if (layout.isPackaged) {
    if (layout.platform === 'darwin') {
      return join(
        layout.resourcesPath,
        '..',
        'Library',
        'LoginItems',
        'Agent Harbor Background Process.app',
        'Contents',
        'MacOS',
        binaryName,
      );
    }
    // On Linux this is a launcher that runs the helper with its bundled
    // runtime from resources/lib/ah-background (scripts/bundle-linux-background.py).
    return join(layout.resourcesPath, 'cli', binaryName);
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
  return installedLinuxBackground(layout.platform, ahBinary);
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
  /** Overrides the resolved binary (`null`: none was found). */
  binaryPath?: string | null;
  /** Where to resolve the binary when `binaryPath` is not given. */
  layout?: BackgroundProcessLayout;
  /**
   * Where problems are reported (packaged apps only). Without it the app
   * keeps the development behaviour: a console warning, and the child's
   * output discarded.
   */
  status?: BackgroundProcessStatus | null;
  /** The startup window; tests shorten it. */
  startupWindowMs?: number;
  spawnImpl?: typeof spawn;
  execFileImpl?: typeof execFile;
  logger?: Logger;
}

/**
 * Register Tier 1 for login (when asked) and start it if it is not running.
 *
 * This returns before the outcome is known: the outcome arrives through the
 * child's events and is reported to `options.status`, so the app's startup
 * never waits on the Background Process.
 */
export function ensureBackgroundProcessRunning(options: EnsureBackgroundProcessOptions): void {
  const logger = options.logger ?? console;
  const status = options.status ?? null;
  const binary =
    options.binaryPath === undefined
      ? getBackgroundProcessBinaryPath(options.layout, options.ahBinary)
      : options.binaryPath;
  if (!binary || !existsSync(binary)) {
    logger.warn(
      '[background] ah-background not found; the tray icon and launcher hotkeys are unavailable',
    );
    // A packaged app always has an expected path (`binary` is only null in
    // a development run that found no build).
    if (status && binary) status.recordProblem({ state: 'missing', expectedPath: binary });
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

  // A packaged app sends the child's stdout and stderr to its log. The child
  // gets the descriptor itself, so no pipe ties the detached child to the app.
  let stdio: StdioOptions = 'ignore';
  let output: BackgroundProcessOutput | undefined;
  let logFd: number | null = null;
  if (status) {
    const opened = openBackgroundProcessLog(status.logPath);
    if ('fd' in opened) {
      logFd = opened.fd;
      stdio = ['ignore', opened.fd, opened.fd];
      output = { offset: opened.offset };
    } else {
      logger.warn(`[background] could not open ${status.logPath}: ${opened.error}`);
      output = { unavailable: opened.error };
    }
  }

  let child: ChildProcess;
  try {
    child = (options.spawnImpl ?? spawn)(binary, [], { detached: true, stdio, env });
  } catch (error) {
    // Most spawn failures arrive as an `error` event; the few Node throws
    // synchronously (bad arguments, no descriptors left) must not take the
    // app's startup down with them.
    logger.warn('[background] could not start ah-background:', error);
    const errno = error as NodeJS.ErrnoException;
    status?.recordProblem({
      state: 'failed-to-start',
      expectedPath: binary,
      spawnError: { code: errno.code ?? 'UNKNOWN', message: errno.message ?? String(error) },
      output,
    });
    return;
  } finally {
    // The child has its own copy of the descriptor once spawn returns.
    if (logFd !== null) closeSync(logFd);
  }
  if (status && output) {
    watchChild(child, {
      binary,
      status,
      output,
      startupWindowMs: options.startupWindowMs ?? BACKGROUND_PROCESS_STARTUP_WINDOW_MS,
    });
  }
  child.on('error', error => logger.warn('[background] could not start ah-background:', error));
  child.unref();
}

/**
 * Classify one spawn's outcome (§ Detection) and report it once:
 * - `error` before `spawn`: the OS did not run it (`failed-to-start`);
 * - still running when the startup window ends, or exit code 0 at any time
 *   ("already running", or the tray's Quit): healthy;
 * - a non-zero code or a signal within the window: `failed-to-start`;
 *   after it: `exited`.
 * Nothing is reported after the app's `before-quit`.
 */
function watchChild(
  child: ChildProcess,
  context: {
    binary: string;
    status: BackgroundProcessStatus;
    output: BackgroundProcessOutput;
    startupWindowMs: number;
  },
): void {
  const { binary, status, output, startupWindowMs } = context;
  let spawnedAt: number | null = null;
  let windowTimer: NodeJS.Timeout | null = null;
  let healthyReported = false;
  let failureReported = false;

  const reportHealthy = () => {
    if (healthyReported || failureReported || status.isQuitting) return;
    healthyReported = true;
    status.recordHealthy();
  };

  child.on('spawn', () => {
    spawnedAt = Date.now();
    windowTimer = setTimeout(reportHealthy, startupWindowMs);
    // The window must not keep a quitting app alive.
    windowTimer.unref();
  });

  child.on('error', (error: NodeJS.ErrnoException) => {
    // After a successful spawn, `error` means a failed kill or message,
    // which says nothing about whether the Background Process runs.
    if (spawnedAt !== null || failureReported || status.isQuitting) return;
    failureReported = true;
    status.recordProblem({
      state: 'failed-to-start',
      expectedPath: binary,
      spawnError: { code: error.code ?? 'UNKNOWN', message: error.message },
      output,
    });
  });

  child.on('exit', (code, signal) => {
    if (windowTimer) clearTimeout(windowTimer);
    if (spawnedAt === null || status.isQuitting) return;
    if (code === 0) {
      reportHealthy();
      return;
    }
    if (failureReported) return;
    failureReported = true;
    const ranForMs = Date.now() - spawnedAt;
    status.recordProblem({
      state: ranForMs < startupWindowMs ? 'failed-to-start' : 'exited',
      expectedPath: binary,
      exitCode: signal ? null : code,
      signal,
      ranForMs,
      output,
    });
  });
}

export interface StartBackgroundProcessOptions
  extends Pick<
    EnsureBackgroundProcessOptions,
    'ahBinary' | 'appBinary' | 'startupWindowMs' | 'spawnImpl' | 'execFileImpl' | 'logger'
  > {
  layout?: BackgroundProcessLayout;
  /** Defaults to `app.getPath('userData')`. */
  userDataDir?: string;
  /** Defaults to `longVersionString`. */
  appVersion?: string;
  statusDependencies?: Partial<BackgroundProcessStatusDependencies>;
}

/**
 * What the app does at launch: a packaged app gets a status (record,
 * notification, dialog) and registers Tier 1 for login; an unpackaged run
 * gets neither. Returns the status, which the Help menu's "Background Process
 * Status…" item opens, or `null` when there is none.
 */
export function startBackgroundProcess(
  options: StartBackgroundProcessOptions,
): BackgroundProcessStatus | null {
  const layout = options.layout ?? currentBackgroundProcessLayout();
  const status = createBackgroundProcessStatus({
    isPackaged: layout.isPackaged,
    userDataDir: options.userDataDir,
    appVersion: options.appVersion,
    platform: layout.platform,
    dependencies: options.statusDependencies,
  });
  ensureBackgroundProcessRunning({
    ahBinary: options.ahBinary,
    appBinary: options.appBinary,
    registerAutostart: layout.isPackaged,
    layout,
    status,
    startupWindowMs: options.startupWindowMs,
    spawnImpl: options.spawnImpl,
    execFileImpl: options.execFileImpl,
    logger: options.logger,
  });
  return status;
}
