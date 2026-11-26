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
 *
 * A packaged AppImage runs from a temporary mount that is gone once the app
 * quits, so on the runtime's mount it registers and starts the image itself,
 * `$APPIMAGE --background-process`, which the image's dispatcher
 * (build-resources/linux-dispatcher.sh) sends to the bundled `ah-background`
 * without Electron (specs/Agent-Harbor-GUI.md § "Background Process Login
 * Start From an AppImage"). There the GUI starts nothing itself while the
 * login unit runs (rule 3): `install` starts the unit, and the GUI reads the
 * unit's state instead of watching a child.
 */

import { app } from 'electron';
import { execFile, spawn, type ChildProcess, type StdioOptions } from 'child_process';
import { accessSync, chmodSync, closeSync, constants, existsSync, mkdirSync } from 'fs';
import { constants as osConstants, homedir } from 'os';
import { basename, delimiter, dirname, isAbsolute, join } from 'path';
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

/** The argument the AppImage dispatcher sends to `ah-background`. */
export const APPIMAGE_BACKGROUND_PROCESS_ARG = '--background-process';

/**
 * The `systemd --user` unit `ah-background install` writes on Linux
 * (`crates/ah-core/src/resident/autostart.rs`, `BACKGROUND_APP`).
 */
export const BACKGROUND_PROCESS_SYSTEMD_UNIT = 'agent-harbor-background.service';

/**
 * The line `ah-background install` prints on stdout when the login
 * supervisor reports the registration running afterwards (rule 3).
 */
const INSTALL_RUNNING_LINE = /^running: yes$/m;

/** What an AppImage registers and starts (rules 1, 3 and 6). */
export interface AppImageBackgroundTarget {
  /** `$APPIMAGE`: the image file. */
  image: string;
  /**
   * Rule 6: the private directory the login start extracts under, when the
   * runtime extracted this GUI (`APPDIR` named `appimage_extracted_*`);
   * `null` on the runtime's FUSE mount.
   */
  extractBase: string | null;
}

/**
 * Rule 6's extraction base: `${XDG_CACHE_HOME:-$HOME/.cache}/agent-harbor/
 * appimage-extract`. A relative `XDG_CACHE_HOME` is ignored, as the XDG Base
 * Directory specification requires
 * (https://specifications.freedesktop.org/basedir-spec/latest/).
 */
export function appImageExtractBase(environment: NodeJS.ProcessEnv): string {
  const xdgCache = environment['XDG_CACHE_HOME'];
  const cache =
    xdgCache && isAbsolute(xdgCache) ? xdgCache : join(environment['HOME'] || homedir(), '.cache');
  return join(cache, 'agent-harbor', 'appimage-extract');
}

/**
 * The AppImage whose `--background-process` start this app registers and
 * spawns, or `null` to register and spawn the launcher itself
 * (specs/Agent-Harbor-GUI.md § "Background Process Login Start From an
 * AppImage", rules 1 to 3 and 6).
 *
 * Only a packaged Linux app with `APPIMAGE` set, whose `APPDIR` is one the
 * image's own runtime made: its FUSE mount, `/tmp/.mount_<name><random>`, or
 * the directory it extracts into, `$TMPDIR/appimage_extracted_<md5>`
 * (AppImageKit and type2-runtime `runtime.c`). The name alone decides: a
 * runtime started with `--appimage-extract-and-run` sets only `APPIMAGE`,
 * `APPDIR` and `ARGV0`, so no `APPIMAGE_EXTRACT_AND_RUN` is left to read
 * (fact A10). Anything else keeps the launcher: a .deb or .rpm has no
 * `APPIMAGE`, and NixOS's `appimage-run` extracts into
 * `$XDG_CACHE_HOME/appimage-run/<sha256>/`, which persists, while
 * `$APPIMAGE` may not be executable there (rule 2).
 */
export function appImageBackgroundTarget(
  layout: BackgroundProcessLayout,
  environment: NodeJS.ProcessEnv,
): AppImageBackgroundTarget | null {
  if (!layout.isPackaged || layout.platform !== 'linux') return null;
  const image = environment['APPIMAGE'];
  const appDir = environment['APPDIR'];
  if (!image || !isAbsolute(image) || !appDir) return null;
  const name = basename(appDir);
  if (name.startsWith('.mount_')) return { image, extractBase: null };
  if (name.startsWith('appimage_extracted_')) {
    return { image, extractBase: appImageExtractBase(environment) };
  }
  return null;
}

/**
 * The environment of the GUI's own start of `$APPIMAGE --background-process`
 * (rule 3): the unit's variables over the GUI's environment. The dispatcher
 * removes `APPIMAGELAUNCHER_DISABLE` and `APPIMAGE_SILENT_INSTALL` again and
 * restores `TMPDIR` from `AH_BACKGROUND_OUTER_TMPDIR`.
 */
function appImageSpawnEnvironment(
  env: NodeJS.ProcessEnv,
  environment: NodeJS.ProcessEnv,
  target: AppImageBackgroundTarget,
): NodeJS.ProcessEnv {
  // AppImageLauncher would otherwise ask again whether to integrate the
  // image the user is running (fact A13), and AppRun would run its licence
  // check, which the start of this GUI has passed (fact A15).
  const spawnEnv: NodeJS.ProcessEnv = {
    ...env,
    APPIMAGELAUNCHER_DISABLE: '1',
    APPIMAGE_SILENT_INSTALL: '1',
  };
  if (target.extractBase) {
    Object.assign(spawnEnv, {
      // The host has no working FUSE: extract, as this GUI's runtime did.
      APPIMAGE_EXTRACT_AND_RUN: '1',
      // A runtime whose Tier 1 exits (also "already running") must not
      // remove a directory another start runs from (fact A16).
      NO_CLEANUP: '1',
      // Extract under the private base, not the shared /tmp.
      TMPDIR: target.extractBase,
      AH_BACKGROUND_OUTER_TMPDIR: environment['TMPDIR'] ?? '',
    });
  }
  return spawnEnv;
}

/**
 * Make rule 6's extraction base before a fallback spawn: `install` makes it
 * too, but may have failed. Private to the user (mode 0700). A failure is
 * only logged: the runtime creates the directory itself.
 */
function prepareExtractBase(base: string, logger: Logger): void {
  try {
    mkdirSync(base, { recursive: true, mode: 0o700 });
    chmodSync(base, 0o700);
  } catch (error) {
    logger.warn(`[background] could not prepare ${base}:`, error);
  }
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
  /**
   * Where to resolve the binary when `binaryPath` is not given, and whether
   * this is a packaged Linux app (see `appImageBackgroundTarget`).
   */
  layout?: BackgroundProcessLayout;
  /** This process's environment; tests pass the AppImage runtime's. */
  environment?: NodeJS.ProcessEnv;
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
  const layout = options.layout ?? currentBackgroundProcessLayout();
  const environment = options.environment ?? process.env;
  const binary =
    options.binaryPath === undefined
      ? getBackgroundProcessBinaryPath(layout, options.ahBinary)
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
  const env: NodeJS.ProcessEnv = { ...environment, AH_BACKGROUND_AH_BIN: options.ahBinary };
  if (options.appBinary) env['AH_BACKGROUND_APP_BIN'] = options.appBinary;
  // The launcher in this app's directory still exists, so it is the one that
  // registers; what it registers, and what is started, is the image when the
  // directory is the image runtime's (`binary` is checked above either way: a
  // dispatcher could not start a launcher that is missing from the image).
  const target = appImageBackgroundTarget(layout, environment);
  const execFileImpl = options.execFileImpl ?? execFile;
  const spawnTier1 = () =>
    spawnBackgroundProcess({
      program: target ? target.image : binary,
      args: target ? [APPIMAGE_BACKGROUND_PROCESS_ARG] : [],
      env: target ? appImageSpawnEnvironment(env, environment, target) : env,
      status,
      startupWindowMs: options.startupWindowMs ?? BACKGROUND_PROCESS_STARTUP_WINDOW_MS,
      spawnImpl: options.spawnImpl ?? spawn,
      logger,
      beforeSpawn: target?.extractBase
        ? () => prepareExtractBase(target.extractBase!, logger)
        : null,
    });

  if (!options.registerAutostart) {
    spawnTier1();
    return;
  }
  const installArgs = target
    ? [
        'install',
        '--appimage',
        target.image,
        ...(target.extractBase ? ['--extract-base', target.extractBase] : []),
      ]
    : ['install', '--binary', binary];
  // Idempotent: reports "unchanged" when the login item already points here.
  execFileImpl(binary, installArgs, { env }, (error, stdout, stderr) => {
    if (error) {
      logger.warn('[background] could not register ah-background to start at login:', error);
    } else {
      logger.log(`[background] ${`${stdout}${stderr}`.trim()}`);
    }
    if (!target) return;
    // Rule 3: while the unit runs, starting Tier 1 here would only hand it
    // this GUI's environment and the GUI runtime's keepalive descriptor
    // (facts A4, A17) and race the unit's Tier 1 for the instance lock.
    if (!error && INSTALL_RUNNING_LINE.test(String(stdout))) {
      if (status) {
        watchLoginUnit({
          image: target.image,
          status,
          startupWindowMs: options.startupWindowMs ?? BACKGROUND_PROCESS_STARTUP_WINDOW_MS,
          execFileImpl,
          logger,
        });
      }
      return;
    }
    spawnTier1();
  });
  // Under rule 2 and for every other layout the start does not wait for the
  // registration, as before.
  if (!target) spawnTier1();
}

/** One start of Tier 1 by the GUI, watched when the app has a status. */
function spawnBackgroundProcess(options: {
  program: string;
  args: string[];
  env: NodeJS.ProcessEnv;
  status: BackgroundProcessStatus | null;
  startupWindowMs: number;
  spawnImpl: typeof spawn;
  logger: Logger;
  beforeSpawn: (() => void) | null;
}): void {
  const { program, args, env, status, logger } = options;
  options.beforeSpawn?.();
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
    child = options.spawnImpl(program, args, {
      detached: true,
      stdio,
      env,
    });
  } catch (error) {
    // Most spawn failures arrive as an `error` event; the few Node throws
    // synchronously (bad arguments, no descriptors left) must not take the
    // app's startup down with them.
    logger.warn('[background] could not start ah-background:', error);
    const errno = error as NodeJS.ErrnoException;
    status?.recordProblem({
      state: 'failed-to-start',
      expectedPath: program,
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
      binary: program,
      status,
      output,
      startupWindowMs: options.startupWindowMs,
    });
  }
  child.on('error', error => logger.warn('[background] could not start ah-background:', error));
  child.unref();
}

/** The last output of a problem the login unit had: it is in the journal. */
const LOGIN_UNIT_OUTPUT: BackgroundProcessOutput = {
  unavailable: `the login unit's output is in the systemd journal (journalctl --user -u ${BACKGROUND_PROCESS_SYSTEMD_UNIT})`,
};

/** `systemctl show`'s `ExecMainCode`: siginfo `si_code` values (sigaction(2)). */
const CLD_EXITED = 1;
const CLD_KILLED = 2;
const CLD_DUMPED = 3;

/** The name of signal `number` (`SIGABRT` for 6), or `SIG<number>`. */
function signalName(number: number): string {
  const found = Object.entries(osConstants.signals).find(([, value]) => value === number);
  return found ? found[0] : `SIG${number}`;
}

/**
 * § "Background Process Problems", Detection, "The AppImage's login unit":
 * when `install` reported the unit running, read it once at the end of the
 * startup window (`systemctl --user show`; org.freedesktop.systemd1(5),
 * https://www.freedesktop.org/software/systemd/man/latest/org.freedesktop.systemd1.html).
 * Later exits are systemd's to restart (`Restart=on-failure`).
 */
function watchLoginUnit(context: {
  image: string;
  status: BackgroundProcessStatus;
  startupWindowMs: number;
  execFileImpl: typeof execFile;
  logger: Logger;
}): void {
  const { image, status, logger } = context;
  const timer = setTimeout(() => {
    if (status.isQuitting) return;
    context.execFileImpl(
      'systemctl',
      [
        '--user',
        'show',
        BACKGROUND_PROCESS_SYSTEMD_UNIT,
        '--property=ActiveState,Result,ExecMainCode,ExecMainStatus',
      ],
      {},
      (error, stdout) => {
        if (status.isQuitting) return;
        const properties = new Map<string, string>();
        for (const line of String(stdout ?? '').split('\n')) {
          const at = line.indexOf('=');
          if (at > 0) properties.set(line.slice(0, at).trim(), line.slice(at + 1).trim());
        }
        const activeState = properties.get('ActiveState');
        if (error || !activeState) {
          logger.warn("[background] could not read the login unit's state:", error ?? stdout);
          return;
        }
        const result = properties.get('Result');
        if (activeState === 'active' || (activeState === 'inactive' && result === 'success')) {
          status.recordHealthy();
          return;
        }
        const code = Number(properties.get('ExecMainCode'));
        const mainStatus = Number(properties.get('ExecMainStatus'));
        const known = Number.isInteger(mainStatus);
        status.recordProblem({
          state: 'failed-to-start',
          expectedPath: image,
          exitCode: code === CLD_EXITED && known ? mainStatus : null,
          signal:
            (code === CLD_KILLED || code === CLD_DUMPED) && known ? signalName(mainStatus) : null,
          output: LOGIN_UNIT_OUTPUT,
        });
      },
    );
  }, context.startupWindowMs);
  // The window must not keep a quitting app alive.
  timer.unref();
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
    | 'ahBinary'
    | 'appBinary'
    | 'environment'
    | 'startupWindowMs'
    | 'spawnImpl'
    | 'execFileImpl'
    | 'logger'
  > {
  layout?: BackgroundProcessLayout;
  /** Defaults to `app.getPath('userData')`. */
  userDataDir?: string;
  /** Defaults to `appVersionString` (`app-version.ts`). */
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
    environment: options.environment,
    status,
    startupWindowMs: options.startupWindowMs,
    spawnImpl: options.spawnImpl,
    execFileImpl: options.execFileImpl,
    logger: options.logger,
  });
  return status;
}
