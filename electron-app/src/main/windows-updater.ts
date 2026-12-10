/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The installed Windows app's update UI (BPP-M2u; specs/Packaging.md §
 * "Windows Updates"). The work is done by `ah-update-helper.exe`
 * (`crates/ah-windows-updater`), which this module drives through its JSON
 * contract:
 *
 * - `check --json` (from the installation directory) answers whether a newer
 *   version is published. It reads `DISABLE_AUTOUPDATER` itself, from the
 *   process, user and machine environment, at every check.
 * - `stage --json` copies the helper to a private directory under
 *   `%LOCALAPPDATA%\Agent Harbor\updates\<32 hex>\`.
 * - `<private copy> apply …` downloads and verifies the MSI, reports
 *   `verified`, waits for this app (and everything else running from the
 *   installation directory) to exit, runs `msiexec`, relaunches the app and
 *   writes `updates\last-result.json`. It never kills anything.
 *
 * This module decides when to check (60 s after start, then every 6 hours),
 * what the user sees (one notification per version per run, one menu item),
 * and, when the user asks to install, does the app's part of the sequence:
 *
 * 1. the live-session test of PKG-AREQ8 item 13: the per-user daemon is not
 *    running, or it lists no session that is queued, provisioning, running,
 *    pausing, resuming or stopping; a daemon that cannot be asked counts as
 *    live. With live sessions nothing is downloaded or closed: the item reads
 *    "Update ready to install when your <n> sessions end", and the app
 *    re-offers the update by notification once the daemon reports none. It
 *    never installs by itself;
 * 2. `stage`, then `apply` started detached so it outlives this app;
 * 3. on `verified`: ask the Background Process to quit through its own quit
 *    path, ask an idle daemon to stop (when a normal stop exists), then quit
 *    this app with `app.quit()`. Nothing is closed before `verified`; an error
 *    before it is shown and leaves everything running.
 *
 * After the relaunch the new version reads `last-result.json` once and shows
 * "Updated to <ver>" or the failure with its log, and removes the private
 * helper directories whose helper no longer runs.
 *
 * The core ({@link WindowsUpdater}, the parsers and the start-up housekeeping)
 * takes every effect as an injected dependency so it is tested on any OS;
 * {@link startWindowsUpdater} binds those to Electron, `child_process` and
 * `fs` and is the only part that runs only on Windows. This file imports no
 * Electron runtime value: the Electron objects come in as parameters.
 */

import { execFile, spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { lstat, readdir, readFile, rm } from 'node:fs/promises';
import { createInterface } from 'node:readline';
import { dirname, join } from 'node:path';
import type { App, Dialog, BrowserWindow } from 'electron';

// ============================================================================
// Constants
// ============================================================================

/** The first check runs this long after start (spec: "at start"; §3.3: after 60 s). */
export const FIRST_CHECK_DELAY_MS = 60_000;

/** Later checks run this often. */
export const CHECK_INTERVAL_MS = 6 * 60 * 60 * 1000;

/**
 * While an update waits for live sessions, the daemon is asked this often
 * whether they have ended. A session list is cheap, but it starts an `ah`
 * process; every two minutes is responsive enough for a prompt that only
 * re-offers the update.
 */
export const SESSIONS_POLL_INTERVAL_MS = 2 * 60 * 1000;

/**
 * Session states that count as live (PKG-AREQ8 item 13). `paused`,
 * `paused_by_budget` and every terminal state hold no running process.
 */
export const LIVE_SESSION_STATUSES: ReadonlySet<string> = new Set([
  'queued',
  'provisioning',
  'running',
  'pausing',
  'resuming',
  'stopping',
]);

/** The menu item's text while `DISABLE_AUTOUPDATER` turns updates off. */
export const UPDATES_DISABLED_LABEL =
  'Updates are turned off on this computer (DISABLE_AUTOUPDATER)';

/**
 * How long after `apply`'s last line the app forgets `last-result.json` once
 * more, in case the helper wrote the file after that line.
 */
export const LAST_RESULT_SETTLE_MS = 10_000;

/** The helper's file name in `resources\cli`. */
export const UPDATE_HELPER_EXE = 'ah-update-helper.exe';

/** The private copies' directory names: 32 hexadecimal digits, nothing else. */
const PRIVATE_DIRECTORY_NAME = /^[0-9a-f]{32}$/i;

// ============================================================================
// The helper's contract
// ============================================================================

/** Installation scope, as `check` reports it. */
export type InstallScope = 'user' | 'machine';

/** What `check --json` answers. */
export type CheckResult =
  | { status: 'disabled'; source: string }
  | { status: 'not-installed' }
  | { status: 'up-to-date'; installed: string }
  | {
      status: 'available';
      installed: string;
      version: string;
      scope: InstallScope;
      installDir: string;
    }
  | { status: 'error'; reason: string };

/** What `stage --json` answers. */
export type StageResult =
  | { status: 'staged'; helper: string; dir: string }
  | { status: 'error'; reason: string };

/** One JSON line of `apply`'s progress. */
export type ApplyEvent =
  | { event: 'checking' }
  | { event: 'downloading'; received: number; total: number }
  | { event: 'verified'; version: string }
  | { event: 'waiting' }
  | { event: 'installing'; scope: string }
  | { event: 'finished'; status: number; msiexecExitCode: number | null; reason: string | null };

/** `last-result.json`, written by `apply` after it ran. */
export interface LastResult {
  version: string;
  status: number;
  msiexecExitCode: number | null;
  restartRequired: boolean;
  log: string | null;
  reason: string | null;
  finishedAt: string;
}

/** `apply`'s exit statuses (the `status` of its `finished` event). */
export const APPLY_STATUS = {
  done: 0,
  turnedOff: 10,
  refusedVerification: 11,
  processesStillRunning: 12,
  msiexecFailed: 13,
  networkOrDisk: 14,
} as const;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function str(record: Record<string, unknown>, key: string): string | null {
  const value = record[key];
  return typeof value === 'string' ? value : null;
}

function num(record: Record<string, unknown>, key: string): number | null {
  const value = record[key];
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

/**
 * The one JSON object a `--json` command printed. The helper prints exactly
 * one; anything else on stdout (a stray line before it) is skipped by taking
 * the last line that parses as an object.
 */
function lastJsonObject(stdout: string): Record<string, unknown> | null {
  const lines = stdout.split(/\r?\n/).map(line => line.trim());
  for (let i = lines.length - 1; i >= 0; i--) {
    const line = lines[i];
    if (!line?.startsWith('{')) continue;
    try {
      const parsed: unknown = JSON.parse(line);
      if (isRecord(parsed)) return parsed;
    } catch {
      // Not this line.
    }
  }
  // A pretty-printed object spans lines.
  try {
    const parsed: unknown = JSON.parse(stdout);
    return isRecord(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

/** Parse `check --json`'s output. Anything outside the contract is an error result. */
export function parseCheckOutput(stdout: string): CheckResult {
  const value = lastJsonObject(stdout);
  if (!value) return { status: 'error', reason: 'the update check printed no result' };
  switch (value['status']) {
    case 'disabled':
      return { status: 'disabled', source: str(value, 'source') ?? 'unknown' };
    case 'not-installed':
      return { status: 'not-installed' };
    case 'up-to-date':
      return { status: 'up-to-date', installed: str(value, 'installed') ?? '' };
    case 'available': {
      const version = str(value, 'version');
      const scope = str(value, 'scope');
      const installDir = str(value, 'installDir');
      if (!version || (scope !== 'user' && scope !== 'machine') || !installDir) {
        return { status: 'error', reason: 'the update check reported an incomplete update' };
      }
      return {
        status: 'available',
        installed: str(value, 'installed') ?? '',
        version,
        scope,
        installDir,
      };
    }
    case 'error':
      return { status: 'error', reason: str(value, 'reason') ?? 'the update check failed' };
    default:
      return { status: 'error', reason: 'the update check printed an unknown result' };
  }
}

/** Parse `stage --json`'s output. */
export function parseStageOutput(stdout: string): StageResult {
  const value = lastJsonObject(stdout);
  if (value?.['status'] === 'staged') {
    const helper = str(value, 'helper');
    const dir = str(value, 'dir');
    if (helper && dir) return { status: 'staged', helper, dir };
    return { status: 'error', reason: 'the update helper did not say where it staged itself' };
  }
  if (value?.['status'] === 'error') {
    return { status: 'error', reason: str(value, 'reason') ?? 'the update could not be prepared' };
  }
  return { status: 'error', reason: 'the update helper printed no result' };
}

/** Parse one line of `apply`'s output; `null` for a line outside the contract. */
export function parseApplyEvent(line: string): ApplyEvent | null {
  let value: unknown;
  try {
    value = JSON.parse(line);
  } catch {
    return null;
  }
  if (!isRecord(value)) return null;
  switch (value['event']) {
    case 'checking':
    case 'waiting':
      return { event: value['event'] };
    case 'downloading':
      return {
        event: 'downloading',
        received: num(value, 'received') ?? 0,
        total: num(value, 'total') ?? 0,
      };
    case 'verified':
      return { event: 'verified', version: str(value, 'version') ?? '' };
    case 'installing':
      return { event: 'installing', scope: str(value, 'scope') ?? '' };
    case 'finished': {
      const status = num(value, 'status');
      if (status === null) return null;
      return {
        event: 'finished',
        status,
        msiexecExitCode: num(value, 'msiexecExitCode'),
        reason: str(value, 'reason'),
      };
    }
    default:
      return null;
  }
}

/** Parse `last-result.json`; `null` when it is not one. */
export function parseLastResult(text: string): LastResult | null {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return null;
  }
  if (!isRecord(value)) return null;
  const version = str(value, 'version');
  const status = num(value, 'status');
  const finishedAt = str(value, 'finishedAt');
  if (!version || status === null || !finishedAt) return null;
  return {
    version,
    status,
    msiexecExitCode: num(value, 'msiexecExitCode'),
    restartRequired: value['restartRequired'] === true,
    log: str(value, 'log'),
    reason: str(value, 'reason'),
    finishedAt,
  };
}

// ============================================================================
// The live-session test (PKG-AREQ8 item 13)
// ============================================================================

/** What the daemon says about live sessions. */
export interface SessionsReport {
  /** Whether the per-user daemon runs (`ah daemon status --json`). */
  daemonRunning: boolean;
  /** Its sessions in a live state; 0 when it does not run. */
  live: number;
}

/**
 * Whether `ah daemon status --json` reports a running daemon. It prints
 * `{"status":"running",…}` (exit 0) or `{"status":"not-running",…}` (exit 1);
 * anything else means the daemon cannot be asked, and throws.
 */
export function parseDaemonStatus(stdout: string): boolean {
  const value = lastJsonObject(stdout);
  if (value?.['status'] === 'running') return true;
  if (value?.['status'] === 'not-running') return false;
  throw new Error('`ah daemon status --json` printed no status');
}

/**
 * The live sessions in `ah --json session list --all`'s output (a
 * `SessionListResponse`: `{"items":[{"status":…},…]}`). Throws when the
 * output is not a session list, because a daemon that cannot be asked counts
 * as live.
 */
export function countLiveSessions(stdout: string): number {
  const value = lastJsonObject(stdout);
  const items = value?.['items'];
  if (!Array.isArray(items)) throw new Error('`ah session list` printed no session list');
  return items.filter(item => isRecord(item) && LIVE_SESSION_STATUSES.has(String(item['status'])))
    .length;
}

// ============================================================================
// The updater
// ============================================================================

/** What a helper run printed and how it exited. */
export interface HelperRun {
  /** The exit status; `null` when the process could not start or was killed. */
  exitCode: number | null;
  stdout: string;
  stderr: string;
}

/** A started `apply`: its stdout lines and its exit. */
export interface ApplyProcess {
  onLine(listener: (line: string) => void): void;
  /** `code` is `null` when the process could not start. */
  onExit(listener: (code: number | null) => void): void;
}

/** A notification the updater shows. */
export interface UpdaterNotice {
  title: string;
  body: string;
  onClick?: () => void;
}

/** The question asked before an install starts. */
export interface InstallConfirmation {
  message: string;
  detail: string;
  confirmLabel: string;
}

/** The updater's menu item, or none. */
export interface UpdateMenuItem {
  label: string;
  enabled: boolean;
  click?: () => void;
}

type Logger = Pick<Console, 'log' | 'warn' | 'error'>;

/** Everything the updater does to the world. */
export interface WindowsUpdaterDependencies {
  /** This app's process id, passed to `apply` (it waits for it to exit). */
  guiPid: number;
  /** Run the installed helper with these arguments. */
  runHelper(args: string[]): Promise<HelperRun>;
  /** Start the private copy detached, so it outlives this app. */
  startApply(helper: string, args: string[], cwd: string): ApplyProcess;
  /** The live-session test; rejects when the daemon cannot be asked. */
  querySessions(): Promise<SessionsReport>;
  /** Ask the Background Process to quit through its own quit path. */
  quitBackgroundProcess(): Promise<void>;
  /**
   * Ask an idle daemon to stop with a normal stop. Absent while no such stop
   * exists for the per-user daemon on this platform; the helper then finds
   * the daemon still running and installs nothing.
   */
  stopIdleDaemon?: () => Promise<void>;
  /** Quit this app gracefully (`app.quit()`, never `app.exit()`). */
  quitApp(): void;
  notify(notice: UpdaterNotice): void;
  confirm(question: InstallConfirmation): Promise<boolean>;
  /** Forget `last-result.json` of an attempt this run already reported. */
  forgetLastResult(): Promise<void>;
  /** Called after every change of {@link WindowsUpdater.menuItem}. */
  onChange(): void;
  setTimer(callback: () => void, ms: number): unknown;
  clearTimer(handle: unknown): void;
  logger: Logger;
}

interface UpdateOffer {
  version: string;
  scope: InstallScope;
  installDir: string;
}

/** Where the updater is; the menu item follows from it. */
export type UpdaterState =
  | { kind: 'inactive' }
  | { kind: 'idle' }
  | { kind: 'disabled'; source: string }
  | ({ kind: 'available' } & UpdateOffer)
  | ({ kind: 'pending-sessions'; live: number | null } & UpdateOffer)
  | ({ kind: 'installing'; phase: InstallPhase; percent: number | null } & UpdateOffer)
  | ({ kind: 'closing' } & UpdateOffer);

type InstallPhase = 'preparing' | 'downloading' | 'verified' | 'waiting' | 'installing';

/** "your 2 sessions end", "your session ends", "your sessions end" (count unknown). */
function sessionsEndPhrase(live: number | null): string {
  if (live === 1) return 'your session ends';
  if (live === null || live <= 0) return 'your sessions end';
  return `your ${live} sessions end`;
}

export class WindowsUpdater {
  private state: UpdaterState = { kind: 'idle' };
  private checkTimer: unknown = null;
  private sessionsTimer: unknown = null;
  private stopped = false;
  private checking = false;
  /** Versions this run has already announced; a dismissed notice is not repeated. */
  private readonly announced = new Set<string>();

  constructor(private readonly deps: WindowsUpdaterDependencies) {}

  /** The current state (for tests and diagnostics). */
  get current(): UpdaterState {
    return this.state;
  }

  /** Schedule the first check. */
  start(): void {
    this.scheduleCheck(FIRST_CHECK_DELAY_MS);
  }

  /** Stop every timer; a running `apply` is unaffected (it outlives the app). */
  stop(): void {
    this.stopped = true;
    this.clearCheckTimer();
    this.clearSessionsTimer();
  }

  /** The item for the tray or application menu, or `null` for none. */
  menuItem(): UpdateMenuItem | null {
    const state = this.state;
    switch (state.kind) {
      case 'inactive':
      case 'idle':
        return null;
      case 'disabled':
        return { label: UPDATES_DISABLED_LABEL, enabled: false };
      case 'available':
        return {
          label: `Install Agent Harbor ${state.version}…`,
          enabled: true,
          click: () => void this.requestInstall(),
        };
      case 'pending-sessions':
        // Clicking asks again; it installs only if the sessions have ended.
        return {
          label: `Update ready to install when ${sessionsEndPhrase(state.live)}`,
          enabled: true,
          click: () => void this.requestInstall(),
        };
      case 'installing':
        return { label: this.installingLabel(state), enabled: false };
      case 'closing':
        return { label: `Installing Agent Harbor ${state.version}…`, enabled: false };
    }
  }

  private installingLabel(state: Extract<UpdaterState, { kind: 'installing' }>): string {
    switch (state.phase) {
      case 'preparing':
        return `Preparing Agent Harbor ${state.version}…`;
      case 'downloading':
        return state.percent === null
          ? `Downloading Agent Harbor ${state.version}…`
          : `Downloading Agent Harbor ${state.version}… ${state.percent}%`;
      case 'verified':
      case 'waiting':
      case 'installing':
        return `Installing Agent Harbor ${state.version}…`;
    }
  }

  private setState(state: UpdaterState): void {
    this.state = state;
    this.deps.onChange();
  }

  private scheduleCheck(ms: number): void {
    if (this.stopped || this.state.kind === 'inactive') return;
    this.clearCheckTimer();
    this.checkTimer = this.deps.setTimer(() => {
      this.checkTimer = null;
      void this.check().finally(() => this.scheduleCheck(CHECK_INTERVAL_MS));
    }, ms);
  }

  private clearCheckTimer(): void {
    if (this.checkTimer !== null) this.deps.clearTimer(this.checkTimer);
    this.checkTimer = null;
  }

  private clearSessionsTimer(): void {
    if (this.sessionsTimer !== null) this.deps.clearTimer(this.sessionsTimer);
    this.sessionsTimer = null;
  }

  /**
   * Run one `check`. Shows nothing when there is no update, when updates are
   * turned off (only the menu item says so) or when the check fails (logged).
   * Skipped while an install is under way.
   */
  async check(): Promise<void> {
    if (this.checking || this.installBusy()) return;
    if (this.state.kind === 'inactive') return;
    this.checking = true;
    try {
      let run: HelperRun;
      try {
        run = await this.deps.runHelper(['check', '--json']);
      } catch (error) {
        this.deps.logger.error(
          '[windows-updater] The update check could not run:',
          describe(error),
        );
        return;
      }
      const result = parseCheckOutput(run.stdout);
      // An install may have started while the check ran.
      if (this.installBusy()) return;
      switch (result.status) {
        case 'not-installed':
          // Not installed by our MSI: no updates from here, ever, this run.
          this.deps.logger.log(
            '[windows-updater] Not installed by the Agent Harbor MSI; updates stay off',
          );
          this.clearCheckTimer();
          this.clearSessionsTimer();
          this.setState({ kind: 'inactive' });
          return;
        case 'disabled':
          this.deps.logger.log(`[windows-updater] DISABLE_AUTOUPDATER is set (${result.source})`);
          this.clearSessionsTimer();
          this.setState({ kind: 'disabled', source: result.source });
          return;
        case 'up-to-date':
          this.clearSessionsTimer();
          this.setState({ kind: 'idle' });
          return;
        case 'error':
          this.deps.logger.error(
            `[windows-updater] The update check failed (exit ${run.exitCode ?? 'none'}): ${result.reason}`,
          );
          return;
        case 'available': {
          const offer: UpdateOffer = {
            version: result.version,
            scope: result.scope,
            installDir: result.installDir,
          };
          if (this.state.kind === 'pending-sessions') {
            // Still waiting for the sessions; offer the newest version when they end.
            this.setState({ ...this.state, ...offer });
            return;
          }
          this.setState({ kind: 'available', ...offer });
          this.announce(offer);
          return;
        }
      }
    } finally {
      this.checking = false;
    }
  }

  /** Whether an install is under way (the state may change across an await). */
  private installBusy(): boolean {
    return this.state.kind === 'installing' || this.state.kind === 'closing';
  }

  private announce(offer: UpdateOffer): void {
    if (this.announced.has(offer.version)) return;
    this.announced.add(offer.version);
    this.deps.notify({
      title: `Agent Harbor ${offer.version} is available`,
      body: 'Click to install it. Agent Harbor closes while it installs and opens again.',
      onClick: () => void this.requestInstall(),
    });
  }

  /**
   * The user asked to install (menu item or notification). Runs the
   * live-session test, asks for confirmation, stages the helper and starts
   * `apply`. Nothing is closed here.
   */
  async requestInstall(): Promise<void> {
    const state = this.state;
    if (state.kind !== 'available' && state.kind !== 'pending-sessions') return;
    const offer: UpdateOffer = {
      version: state.version,
      scope: state.scope,
      installDir: state.installDir,
    };
    this.clearSessionsTimer();
    this.setState({ kind: 'installing', phase: 'preparing', percent: null, ...offer });

    const live = await this.liveSessions();
    if (live !== 0) {
      this.waitForSessions(offer, live);
      return;
    }

    const confirmed = await this.deps
      .confirm(installConfirmation(offer))
      .catch((error: unknown) => {
        this.deps.logger.error(
          '[windows-updater] Could not ask for confirmation:',
          describe(error),
        );
        return false;
      });
    if (!confirmed) {
      this.setState({ kind: 'available', ...offer });
      return;
    }

    let stage: StageResult;
    try {
      stage = parseStageOutput((await this.deps.runHelper(['stage', '--json'])).stdout);
    } catch (error) {
      stage = { status: 'error', reason: describe(error) };
    }
    if (stage.status !== 'staged') {
      this.failBeforeVerified(offer, stage.reason);
      return;
    }

    let apply: ApplyProcess;
    try {
      apply = this.deps.startApply(
        stage.helper,
        [
          'apply',
          '--install-dir',
          offer.installDir,
          '--version',
          offer.version,
          '--gui-pid',
          String(this.deps.guiPid),
        ],
        stage.dir,
      );
    } catch (error) {
      this.failBeforeVerified(offer, describe(error));
      return;
    }
    this.followApply(offer, apply);
  }

  /** The number of live sessions, or `null` when the daemon cannot be asked. */
  private async liveSessions(): Promise<number | null> {
    try {
      const report = await this.deps.querySessions();
      return report.daemonRunning ? report.live : 0;
    } catch (error) {
      this.deps.logger.warn(
        '[windows-updater] The daemon could not be asked for its sessions; treating them as live:',
        describe(error),
      );
      return null;
    }
  }

  /** Defer: nothing downloaded, nothing closed; re-offer when the sessions end. */
  private waitForSessions(offer: UpdateOffer, live: number | null): void {
    this.setState({ kind: 'pending-sessions', live, ...offer });
    this.scheduleSessionsPoll();
  }

  private scheduleSessionsPoll(): void {
    if (this.stopped) return;
    this.clearSessionsTimer();
    this.sessionsTimer = this.deps.setTimer(() => {
      this.sessionsTimer = null;
      void this.pollSessions();
    }, SESSIONS_POLL_INTERVAL_MS);
  }

  private async pollSessions(): Promise<void> {
    if (this.state.kind !== 'pending-sessions') return;
    const live = await this.liveSessions();
    const state = this.state;
    if (state.kind !== 'pending-sessions') return;
    const offer: UpdateOffer = {
      version: state.version,
      scope: state.scope,
      installDir: state.installDir,
    };
    if (live === 0) {
      // Re-offer; never install by itself.
      this.setState({ kind: 'available', ...offer });
      this.deps.notify({
        title: `Agent Harbor ${offer.version} is ready to install`,
        body: 'Your sessions have ended. Click to install the update.',
        onClick: () => void this.requestInstall(),
      });
      return;
    }
    if (live !== state.live) this.setState({ ...state, live });
    this.scheduleSessionsPoll();
  }

  private failBeforeVerified(offer: UpdateOffer, reason: string): void {
    this.deps.logger.error(`[windows-updater] Updating to ${offer.version} failed: ${reason}`);
    this.setState({ kind: 'available', ...offer });
    this.deps.notify({ title: 'Agent Harbor could not be updated', body: reason });
  }

  /** Relay `apply`'s progress; close what this app owns on `verified`. */
  private followApply(offer: UpdateOffer, apply: ApplyProcess): void {
    let finished = false;
    apply.onLine(line => {
      const event = parseApplyEvent(line.trim());
      if (!event) return;
      switch (event.event) {
        case 'checking':
          this.progress(offer, 'preparing', null);
          return;
        case 'downloading': {
          const percent =
            event.total > 0
              ? Math.min(100, Math.floor((event.received * 100) / event.total))
              : null;
          this.progress(offer, 'downloading', percent);
          return;
        }
        case 'verified':
          this.progress(offer, 'verified', null);
          void this.closeForInstall(offer);
          return;
        case 'waiting':
          this.progress(offer, 'waiting', null);
          return;
        case 'installing':
          this.progress(offer, 'installing', null);
          return;
        case 'finished':
          finished = true;
          void this.finished(offer, event);
          return;
      }
    });
    apply.onExit(code => {
      if (finished) return;
      // Before `verified` nothing was closed: report and offer the update again.
      const state = this.state;
      if (
        state.kind === 'installing' &&
        (state.phase === 'preparing' || state.phase === 'downloading')
      ) {
        this.failBeforeVerified(
          offer,
          code === null
            ? 'the update helper could not start'
            : `the update helper stopped (exit ${code})`,
        );
      }
    });
  }

  private progress(offer: UpdateOffer, phase: InstallPhase, percent: number | null): void {
    const state = this.state;
    // Once closing (or deferred), later progress changes nothing here.
    if (state.kind !== 'installing') return;
    if (state.phase === phase && state.percent === percent) return;
    this.setState({ kind: 'installing', phase, percent, ...offer });
  }

  /**
   * `apply` verified the package and now waits for this app to exit. The
   * sessions are asked again first: one started during the download must not
   * lose its app (a quit of a GUI with live sessions is a force-quit, PKG-AREQ8
   * item 13). With live sessions nothing is closed; the helper finds this app
   * still running after its wait, installs nothing and reports it, and the
   * update waits as pending.
   */
  private async closeForInstall(offer: UpdateOffer): Promise<void> {
    let report: SessionsReport | null;
    try {
      report = await this.deps.querySessions();
    } catch (error) {
      this.deps.logger.warn(
        '[windows-updater] The daemon could not be asked again:',
        describe(error),
      );
      report = null;
    }
    if (report === null || (report.daemonRunning && report.live > 0)) {
      this.deps.logger.warn(
        '[windows-updater] Sessions started during the download; not closing anything',
      );
      this.waitForSessions(offer, report?.live ?? null);
      return;
    }
    this.setState({ kind: 'closing', ...offer });
    try {
      await this.deps.quitBackgroundProcess();
    } catch (error) {
      // The helper sees it still running, installs nothing and says so.
      this.deps.logger.error(
        '[windows-updater] Could not ask the Background Process to quit:',
        describe(error),
      );
    }
    if (report.daemonRunning) {
      if (this.deps.stopIdleDaemon) {
        try {
          await this.deps.stopIdleDaemon();
        } catch (error) {
          this.deps.logger.error(
            '[windows-updater] Could not stop the idle daemon:',
            describe(error),
          );
        }
      } else {
        this.deps.logger.warn(
          '[windows-updater] The idle daemon has no normal stop here; the update installs only once it has exited',
        );
      }
    }
    this.deps.quitApp();
  }

  /** `apply` finished while this app still runs: show the outcome. */
  private async finished(
    offer: UpdateOffer,
    event: Extract<ApplyEvent, { event: 'finished' }>,
  ): Promise<void> {
    if (this.state.kind === 'closing') {
      // This app is quitting; the relaunched app reports from last-result.json.
      return;
    }
    // This run reports the attempt (or deliberately abandoned it), so the next
    // start must not report it again. The helper may write the file just
    // after its last line, so it is forgotten now and once more shortly after.
    this.forgetLastResult();
    if (!this.stopped) this.deps.setTimer(() => this.forgetLastResult(), LAST_RESULT_SETTLE_MS);
    if (this.state.kind === 'pending-sessions') {
      // Deferred after `verified`: the helper gave up waiting; nothing to show.
      return;
    }
    if (event.status === APPLY_STATUS.done) {
      // Up to date after all (someone else installed it).
      this.setState({ kind: 'idle' });
      return;
    }
    if (event.status === APPLY_STATUS.turnedOff) {
      this.setState({ kind: 'disabled', source: 'unknown' });
      return;
    }
    this.failBeforeVerified(
      offer,
      event.reason ?? `the update helper exited with status ${event.status}`,
    );
  }

  private forgetLastResult(): void {
    this.deps.forgetLastResult().catch((error: unknown) => {
      this.deps.logger.warn(
        '[windows-updater] Could not remove last-result.json:',
        describe(error),
      );
    });
  }
}

function installConfirmation(offer: UpdateOffer): InstallConfirmation {
  const detail =
    'Agent Harbor downloads the update, closes while it installs, and opens again when it is done.' +
    (offer.scope === 'machine'
      ? ' Agent Harbor is installed for all users, so Windows will ask for administrator approval.'
      : '');
  return {
    message: `Install Agent Harbor ${offer.version}?`,
    detail,
    confirmLabel: 'Install',
  };
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

// ============================================================================
// Start-up housekeeping
// ============================================================================

/** The file operations the start-up housekeeping uses. */
export interface UpdatesFs {
  readFile(path: string): Promise<string>;
  readdir(path: string): Promise<string[]>;
  /** `lstat`: whether `path` is a real directory (not a link or junction). */
  isPlainDirectory(path: string): Promise<boolean>;
  /** Remove a file; rejects with the error's `code` (`ENOENT`, `EBUSY`, `EPERM`, …). */
  removeFile(path: string): Promise<void>;
  removeTree(path: string): Promise<void>;
}

/** The record of the last result this installation has shown. */
export interface LastResultMemory {
  get(): string | null;
  set(finishedAt: string): void;
}

function errorCode(error: unknown): string | undefined {
  return isRecord(error) && typeof error['code'] === 'string' ? error['code'] : undefined;
}

/**
 * Show `last-result.json` once: "Updated to <ver>", or the failure with its
 * log. A result already shown (same `finishedAt`) is not shown again. The
 * file is removed after reading. Returns the private directory of a failed
 * attempt's log, which the stale-directory cleanup keeps for this run so the
 * log the notice names still exists.
 */
export async function reportLastResult(
  updatesDir: string,
  fs: UpdatesFs,
  memory: LastResultMemory,
  notify: (notice: UpdaterNotice) => void,
  logger: Logger,
): Promise<string | null> {
  const path = join(updatesDir, 'last-result.json');
  let text: string;
  try {
    text = await fs.readFile(path);
  } catch (error) {
    if (errorCode(error) !== 'ENOENT')
      logger.warn('[windows-updater] Could not read last-result.json:', describe(error));
    return null;
  }
  const result = parseLastResult(text);
  let keep: string | null = null;
  if (!result) {
    logger.warn('[windows-updater] last-result.json is not an update result; removing it');
  } else if (memory.get() !== result.finishedAt) {
    memory.set(result.finishedAt);
    if (result.status === APPLY_STATUS.done) {
      notify({
        title: `Updated to ${result.version}`,
        body: result.restartRequired
          ? 'Restart Windows to finish the update: some files are replaced at the next restart.'
          : `Agent Harbor ${result.version} is installed.`,
      });
    } else {
      const reason =
        result.reason ??
        (result.msiexecExitCode !== null
          ? `Windows Installer exited with ${result.msiexecExitCode}`
          : `the update helper exited with status ${result.status}`);
      notify({
        title: `Agent Harbor could not be updated to ${result.version}`,
        body: result.log ? `${reason}. Log: ${result.log}` : reason,
      });
      if (result.log) keep = privateDirectoryOf(updatesDir, result.log);
    }
  }
  await fs.removeFile(path).catch((error: unknown) => {
    if (errorCode(error) !== 'ENOENT')
      logger.warn('[windows-updater] Could not remove last-result.json:', describe(error));
  });
  return keep;
}

/** The `updates\<32 hex>` directory that holds `file`, if it is in one. */
function privateDirectoryOf(updatesDir: string, file: string): string | null {
  const parent = dirname(file);
  if (dirname(parent).toLowerCase() !== updatesDir.toLowerCase()) return null;
  const name = parent.slice(updatesDir.length).replace(/^[\\/]+/, '');
  return PRIVATE_DIRECTORY_NAME.test(name) ? name : null;
}

/**
 * Remove the private helper directories (`updates\<32 hex>\`) whose helper
 * no longer runs. Only directories with exactly that name, and only real
 * directories (never a link or junction), are touched; nothing else under
 * `updates\` is. Whether the helper runs is answered by Windows itself: the
 * image of a running process cannot be deleted, so the helper's executable is
 * removed first and a directory whose executable is in use (`EBUSY`, `EPERM`,
 * `EACCES`) is left alone.
 */
export async function removeStaleHelperDirectories(
  updatesDir: string,
  fs: UpdatesFs,
  logger: Logger,
  keep: ReadonlySet<string> = new Set(),
): Promise<string[]> {
  let names: string[];
  try {
    names = await fs.readdir(updatesDir);
  } catch (error) {
    if (errorCode(error) !== 'ENOENT')
      logger.warn('[windows-updater] Could not list the updates directory:', describe(error));
    return [];
  }
  const removed: string[] = [];
  for (const name of names) {
    if (!PRIVATE_DIRECTORY_NAME.test(name) || keep.has(name.toLowerCase()) || keep.has(name))
      continue;
    const dir = join(updatesDir, name);
    try {
      if (!(await fs.isPlainDirectory(dir))) continue;
      try {
        await fs.removeFile(join(dir, UPDATE_HELPER_EXE));
      } catch (error) {
        if (errorCode(error) !== 'ENOENT') {
          // Running (or not ours to remove): leave the directory alone.
          continue;
        }
      }
      await fs.removeTree(dir);
      removed.push(name);
    } catch (error) {
      logger.warn(`[windows-updater] Could not remove ${dir}:`, describe(error));
    }
  }
  return removed;
}

// ============================================================================
// Electron and Windows bindings
// ============================================================================

/** What {@link startWindowsUpdater} needs from the app. */
export interface WindowsUpdaterHost {
  app: Pick<App, 'isPackaged' | 'quit'>;
  dialog: Pick<Dialog, 'showMessageBox'>;
  /** The window a confirmation is attached to, if one is open. */
  getWindow: () => BrowserWindow | null;
  notify: (notice: UpdaterNotice) => void;
  /** `ah.exe` in `resources\cli`. */
  ahBinary: string;
  /** Persisted `finishedAt` of the last result shown. */
  memory: LastResultMemory;
  /** Rebuild the menus that show {@link WindowsUpdater.menuItem}. */
  onChange: () => void;
  logger?: Logger;
}

/** Run `file args` and collect its output; never rejects for a non-zero exit. */
function runCollect(file: string, args: string[], timeoutMs: number): Promise<HelperRun> {
  return new Promise(resolve => {
    execFile(
      file,
      args,
      { timeout: timeoutMs, windowsHide: true, maxBuffer: 16 * 1024 * 1024 },
      (error, stdout, stderr) => {
        const code = error ? (typeof error.code === 'number' ? error.code : null) : 0;
        const message =
          error && code === null ? `${String(stderr)}${error.message}` : String(stderr);
        resolve({ exitCode: code, stdout: String(stdout), stderr: message });
      },
    );
  });
}

/** The live-session test through the installed `ah`. */
async function querySessionsWithAh(ahBinary: string): Promise<SessionsReport> {
  // The PID file first: a daemon that is not running is not started by asking.
  const status = await runCollect(ahBinary, ['daemon', 'status', '--json'], 30_000);
  if (!parseDaemonStatus(status.stdout)) return { daemonRunning: false, live: 0 };
  const list = await runCollect(ahBinary, ['--json', 'session', 'list', '--all'], 60_000);
  if (list.exitCode !== 0) {
    throw new Error(
      `ah session list exited with ${list.exitCode ?? 'no status'}: ${list.stderr.trim()}`,
    );
  }
  return { daemonRunning: true, live: countLiveSessions(list.stdout) };
}

function startDetachedApply(helper: string, args: string[], cwd: string): ApplyProcess {
  // Detached, with its working directory in its own private directory (not
  // the installation directory, which msiexec replaces), and unreferenced so
  // this app can quit while it runs. Its stdout is a pipe this app reads while
  // it lives; the helper ignores a broken pipe after the app exits.
  const child = spawn(helper, args, {
    cwd,
    detached: true,
    stdio: ['ignore', 'pipe', 'ignore'],
    windowsHide: true,
  });
  child.unref();
  const lines: Array<(line: string) => void> = [];
  const exits: Array<(code: number | null) => void> = [];
  let exited = false;
  const exit = (code: number | null) => {
    if (exited) return;
    exited = true;
    for (const listener of exits) listener(code);
  };
  if (child.stdout) {
    createInterface({ input: child.stdout }).on('line', line => {
      for (const listener of lines) listener(line);
    });
  }
  child.on('error', () => exit(null));
  child.on('close', code => exit(code));
  return {
    onLine: listener => void lines.push(listener),
    onExit: listener => void exits.push(listener),
  };
}

const nodeUpdatesFs: UpdatesFs = {
  readFile: path => readFile(path, 'utf8'),
  readdir: path => readdir(path),
  isPlainDirectory: async path => {
    const stats = await lstat(path);
    return stats.isDirectory() && !stats.isSymbolicLink();
  },
  removeFile: path => rm(path),
  removeTree: path => rm(path, { recursive: true }),
};

/**
 * Start the updater in a packaged Windows app installed with its helper, or
 * return `null`. Runs the start-up housekeeping (last result, stale private
 * directories) and schedules the first check.
 */
export function startWindowsUpdater(host: WindowsUpdaterHost): WindowsUpdater | null {
  const logger = host.logger ?? console;
  if (process.platform !== 'win32' || !host.app.isPackaged) return null;
  const helper = join(process.resourcesPath, 'cli', UPDATE_HELPER_EXE);
  if (!existsSync(helper)) {
    logger.log('[windows-updater] No update helper in this installation; updates stay off');
    return null;
  }
  const localAppData = process.env['LOCALAPPDATA'];
  const updatesDir = localAppData ? join(localAppData, 'Agent Harbor', 'updates') : null;

  if (updatesDir) {
    void reportLastResult(updatesDir, nodeUpdatesFs, host.memory, host.notify, logger).then(keep =>
      removeStaleHelperDirectories(
        updatesDir,
        nodeUpdatesFs,
        logger,
        keep ? new Set([keep.toLowerCase()]) : new Set(),
      ),
    );
  }

  const backgroundProcess = join(process.resourcesPath, 'cli', 'ah-background.exe');
  const updater = new WindowsUpdater({
    guiPid: process.pid,
    runHelper: args => runCollect(helper, args, 5 * 60_000),
    startApply: startDetachedApply,
    querySessions: () => querySessionsWithAh(host.ahBinary),
    quitBackgroundProcess: async () => {
      // `ah-background quit`: 0 asked the running instance, 3 none runs.
      const run = await runCollect(backgroundProcess, ['quit'], 30_000);
      if (run.exitCode !== 0 && run.exitCode !== 3) {
        throw new Error(
          `ah-background quit exited with ${run.exitCode ?? 'no status'}: ${run.stderr.trim()}`,
        );
      }
    },
    // The per-user daemon has no normal (non-force) stop on Windows yet; see
    // the dependency's documentation.
    stopIdleDaemon: undefined,
    quitApp: () => host.app.quit(),
    notify: host.notify,
    confirm: async question => {
      const options = {
        type: 'question' as const,
        buttons: [question.confirmLabel, 'Cancel'],
        defaultId: 0,
        cancelId: 1,
        message: question.message,
        detail: question.detail,
      };
      const window = host.getWindow();
      const answer = window
        ? await host.dialog.showMessageBox(window, options)
        : await host.dialog.showMessageBox(options);
      return answer.response === 0;
    },
    forgetLastResult: async () => {
      if (!updatesDir) return;
      await rm(join(updatesDir, 'last-result.json'), { force: true });
    },
    onChange: host.onChange,
    setTimer: (callback, ms) => setTimeout(callback, ms),
    clearTimer: handle => clearTimeout(handle as ReturnType<typeof setTimeout>),
    logger,
  });
  updater.start();
  return updater;
}
