/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What a packaged app tells the user when the Background Process
 * (`ah-background`) is missing, does not start or stops
 * (specs/Agent-Harbor-GUI.md § "Background Process Problems").
 *
 * `background-process.ts` detects the outcome of each spawn and reports it
 * here. This module keeps the one record the rest reads
 * (`<userData>/background-process-status.json`), shows the one-time
 * notification and opens the interim Help → "Background Process Status…"
 * dialog. Everything here is asynchronous and off the startup path: a report
 * is queued and handled after `ensureBackgroundProcessRunning` has returned.
 *
 * The child's output goes to `<userData>/logs/ah-background.log`
 * (`openBackgroundProcessLog`), and the last lines a failed spawn wrote are
 * read back from there (`readLastOutput`).
 *
 * Unpackaged runs have no status at all (`createBackgroundProcessStatus`
 * returns `null`): they keep only the console warning.
 */

import { app, clipboard, dialog, shell } from 'electron';
import type { MessageBoxOptions } from 'electron';
import { closeSync, fstatSync, mkdirSync, openSync, renameSync, statSync } from 'fs';
import { mkdir, open, readFile, rename, writeFile } from 'fs/promises';
import { dirname, join } from 'path';
import { appVersionString } from './app-version';
import { REPORT_ISSUE_URL } from './external-links';
import {
  focusAppWindow,
  showNotification,
  type NotificationOptions,
  type NotificationResult,
} from './notifications';

type Logger = Pick<Console, 'log' | 'warn' | 'error'>;

// ============================================================================
// Constants
// ============================================================================

/** The record's file name under `userData`. */
export const BACKGROUND_PROCESS_STATUS_FILE = 'background-process-status.json';

/** The output log, relative to `userData`. */
export const BACKGROUND_PROCESS_LOG_FILE = join('logs', 'ah-background.log');

/** The log is rotated to `<log>.1` at a spawn when it has reached this size. */
export const BACKGROUND_PROCESS_LOG_ROTATE_BYTES = 1024 * 1024;

/** A failure keeps this many of the last lines the child wrote. */
export const LAST_OUTPUT_LINES = 20;

/** Each kept line is cut to this many characters. */
export const LAST_OUTPUT_LINE_CHARS = 500;

/**
 * At most this much of the log's tail is read for the last output. 20 lines
 * of 500 characters fit many times over; a chatty child that wrote megabytes
 * since its spawn is not read in full.
 */
const LAST_OUTPUT_READ_BYTES = 256 * 1024;

/** The Help menu item's label (the spec names it with the ellipsis). */
export const BACKGROUND_PROCESS_STATUS_MENU_LABEL = 'Background Process Status…';

const SCHEMA_VERSION = 1;

// ============================================================================
// Types
// ============================================================================

/** The three problems the spec defines (§ Detection). */
export type BackgroundProcessState = 'missing' | 'failed-to-start' | 'exited';

const STATES: readonly BackgroundProcessState[] = ['missing', 'failed-to-start', 'exited'];

/** The OS refused to run the binary (the child's `error` event). */
export interface BackgroundProcessSpawnError {
  code: string;
  message: string;
}

/** The recorded problem (§ The record). */
export interface BackgroundProcessProblem {
  state: BackgroundProcessState;
  expectedPath: string;
  spawnError: BackgroundProcessSpawnError | null;
  exitCode: number | null;
  signal: string | null;
  ranForMs: number | null;
  detectedAt: string;
  consecutiveFailures: number;
  appVersion: string;
  lastOutput: string[];
  logPath: string;
}

/** The persisted record, schema version 1. */
export interface BackgroundProcessRecord {
  schemaVersion: 1;
  problem: BackgroundProcessProblem | null;
  /** `null` until the GUI has seen a healthy start. */
  lastHealthyAt: string | null;
  /** `<appVersion>|<state>` keys whose notification was attempted. */
  notified: string[];
}

/**
 * Where a failed spawn's output starts in the log, or why there is none:
 * the log could not be opened and the child ran with `stdio: 'ignore'`.
 */
export type BackgroundProcessOutput = { offset: number } | { unavailable: string };

/** What `background-process.ts` reports about one problem. */
export interface BackgroundProcessProblemReport {
  state: BackgroundProcessState;
  expectedPath: string;
  spawnError?: BackgroundProcessSpawnError;
  exitCode?: number | null;
  signal?: string | null;
  ranForMs?: number;
  /** Absent for `missing`, which spawned nothing. */
  output?: BackgroundProcessOutput;
}

/** The Electron and OS services the status uses, injectable for tests. */
export interface BackgroundProcessStatusDependencies {
  notify(options: NotificationOptions): NotificationResult;
  focusApp(): void;
  showMessageBox(options: MessageBoxOptions): Promise<{ response: number }>;
  writeClipboard(text: string): void;
  openExternal(url: string): Promise<void>;
  logger: Logger;
  now(): Date;
}

export interface BackgroundProcessStatusOptions {
  userDataDir: string;
  /** `appVersionString` (`app-version.ts`), e.g. `0.7.0 (1a2b3c4d5e6f)`. */
  appVersion: string;
  /** Selects `{icon}` in the notification text. */
  platform: NodeJS.Platform;
  dependencies?: Partial<BackgroundProcessStatusDependencies>;
}

// ============================================================================
// Text (§ The notification, § The diagnostics entry)
// ============================================================================

const TITLES: Record<BackgroundProcessState, string> = {
  missing: 'Agent Harbor Background Process is missing',
  'failed-to-start': 'Agent Harbor Background Process could not start',
  exited: 'Agent Harbor Background Process stopped',
};

/** `{icon}`: what the platform calls the place the Background Process's icon lives. */
function iconName(platform: NodeJS.Platform): string {
  return platform === 'darwin' ? 'menu-bar icon' : 'tray icon';
}

/** `{exit}`: "exit code 3" or "signal SIGSEGV". */
function exitDescription(problem: Pick<BackgroundProcessProblem, 'exitCode' | 'signal'>): string {
  return problem.signal ? `signal ${problem.signal}` : `exit code ${problem.exitCode}`;
}

/** The notification's title and body for a problem, verbatim from the spec. */
export function backgroundProcessNotificationText(
  problem: Pick<BackgroundProcessProblem, 'state' | 'exitCode' | 'signal'>,
  platform: NodeJS.Platform,
): { title: string; body: string } {
  const icon = iconName(platform);
  const details = 'Details: Help → Background Process Status.';
  switch (problem.state) {
    case 'missing':
      return {
        title: TITLES.missing,
        body: `This copy of Agent Harbor is incomplete, so the ${icon}, the launcher shortcuts and voice entry are unavailable. Reinstall Agent Harbor to restore them. ${details}`,
      };
    case 'failed-to-start':
      return {
        title: TITLES['failed-to-start'],
        body: `The ${icon}, the launcher shortcuts and voice entry are unavailable. ${details}`,
      };
    case 'exited':
      return {
        title: TITLES.exited,
        body: `It exited unexpectedly (${exitDescription(problem)}), so the ${icon}, the launcher shortcuts and voice entry are unavailable until you quit and reopen Agent Harbor. ${details}`,
      };
  }
}

/**
 * The dialog's message and detail for a record. The detail is exactly what
 * "Copy Details" copies. It shows paths and output only as text: nothing in
 * the dialog runs or opens what it displays.
 */
export function backgroundProcessStatusText(record: BackgroundProcessRecord): {
  message: string;
  detail: string;
} {
  const problem = record.problem;
  if (!problem) {
    return {
      message: 'No Background Process problem recorded.',
      detail: `Last healthy start: ${record.lastHealthyAt ?? 'not yet checked'}.`,
    };
  }
  const remedy =
    problem.state === 'missing' ? 'Reinstall Agent Harbor.' : 'Report the details below.';
  const lines = [remedy, '', `State: ${problem.state}`, `Expected path: ${problem.expectedPath}`];
  if (problem.state !== 'missing') {
    lines.push(
      `Exit: ${
        problem.spawnError
          ? `spawn error ${problem.spawnError.code}: ${problem.spawnError.message}`
          : exitDescription(problem)
      }`,
    );
    if (!problem.spawnError && problem.ranForMs !== null) {
      lines.push(`Ran for: ${(problem.ranForMs / 1000).toFixed(1)} s`);
    }
  }
  lines.push(
    `Detected: ${problem.detectedAt}`,
    `Consecutive failures: ${problem.consecutiveFailures}`,
    `App version: ${problem.appVersion}`,
    `Log: ${problem.logPath}`,
  );
  if (problem.state !== 'missing') {
    if (problem.lastOutput.length === 0) {
      lines.push('Last output: No output');
    } else {
      lines.push('Last output:', ...problem.lastOutput);
    }
  }
  return { message: TITLES[problem.state], detail: lines.join('\n') };
}

// ============================================================================
// Timestamps
// ============================================================================

/** ISO 8601 with milliseconds and the local offset, e.g. `2026-11-02T21:14:03.120+02:00`. */
export function localIsoTimestamp(date: Date): string {
  const pad = (value: number, width = 2) => String(value).padStart(width, '0');
  const offsetMinutes = -date.getTimezoneOffset();
  const sign = offsetMinutes >= 0 ? '+' : '-';
  const absolute = Math.abs(offsetMinutes);
  return (
    `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}` +
    `T${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}` +
    `.${pad(date.getMilliseconds(), 3)}${sign}${pad(Math.floor(absolute / 60))}:${pad(absolute % 60)}`
  );
}

// ============================================================================
// Output capture (§ Detection, "Output capture")
// ============================================================================

/** The log opened for one spawn: pass `fd` as the child's stdout and stderr. */
export interface OpenedBackgroundProcessLog {
  fd: number;
  /** The log's size before this spawn wrote anything. */
  offset: number;
}

/**
 * Open the output log for one spawn, with `O_APPEND`, so that the child
 * writes straight into the file, outlives the app and needs no pipe. A log of
 * `BACKGROUND_PROCESS_LOG_ROTATE_BYTES` or more is first renamed to
 * `<log>.1`, replacing an older one. This is synchronous because the spawn
 * needs the descriptor; it is a handful of system calls.
 *
 * Returns the reason instead when the file cannot be opened; the caller then
 * spawns with `stdio: 'ignore'` and reports the output as unavailable.
 */
export function openBackgroundProcessLog(
  logPath: string,
): OpenedBackgroundProcessLog | { error: string } {
  try {
    mkdirSync(dirname(logPath), { recursive: true });
    try {
      if (statSync(logPath).size >= BACKGROUND_PROCESS_LOG_ROTATE_BYTES) {
        renameSync(logPath, `${logPath}.1`);
      }
    } catch (error) {
      // No log yet is the normal first run; any other stat or rename failure
      // only means the log is not rotated this time.
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error;
    }
    // 'a' is O_WRONLY | O_CREAT | O_APPEND.
    const fd = openSync(logPath, 'a', 0o600);
    try {
      return { fd, offset: fstatSync(fd).size };
    } catch (error) {
      closeSync(fd);
      throw error;
    }
  } catch (error) {
    return { error: error instanceof Error ? error.message : String(error) };
  }
}

/**
 * The last `LAST_OUTPUT_LINES` lines written to the log after `offset`, each
 * cut to `LAST_OUTPUT_LINE_CHARS` characters. A log that cannot be read gives
 * one line saying so.
 */
export async function readLastOutput(logPath: string, offset: number): Promise<string[]> {
  let text: string;
  let startedMidLine: boolean;
  try {
    const handle = await open(logPath, 'r');
    try {
      const size = (await handle.stat()).size;
      if (size <= offset) return [];
      const start = Math.max(offset, size - LAST_OUTPUT_READ_BYTES);
      startedMidLine = start > offset;
      const buffer = Buffer.alloc(size - start);
      const { bytesRead } = await handle.read(buffer, 0, buffer.length, start);
      text = buffer.subarray(0, bytesRead).toString('utf8');
    } finally {
      await handle.close();
    }
  } catch (error) {
    return [`unavailable: ${error instanceof Error ? error.message : String(error)}`];
  }
  const lines = text.split('\n');
  // A trailing newline ends the last line; it does not start an empty one.
  if (lines[lines.length - 1] === '') lines.pop();
  // A read that starts inside the log may start inside a line.
  if (startedMidLine) lines.shift();
  return lines
    .slice(-LAST_OUTPUT_LINES)
    .map(line => line.replace(/\r$/, '').slice(0, LAST_OUTPUT_LINE_CHARS));
}

// ============================================================================
// The record
// ============================================================================

function emptyRecord(): BackgroundProcessRecord {
  return { schemaVersion: SCHEMA_VERSION, problem: null, lastHealthyAt: null, notified: [] };
}

const isString = (value: unknown): value is string => typeof value === 'string';
const isNullableNumber = (value: unknown) => value === null || typeof value === 'number';
const isNullableString = (value: unknown) => value === null || typeof value === 'string';

function isProblem(value: unknown): value is BackgroundProcessProblem {
  if (typeof value !== 'object' || value === null) return false;
  const problem = value as Record<string, unknown>;
  const spawnError = problem.spawnError as Record<string, unknown> | null;
  return (
    STATES.includes(problem.state as BackgroundProcessState) &&
    isString(problem.expectedPath) &&
    (spawnError === null ||
      (typeof spawnError === 'object' &&
        isString(spawnError.code) &&
        isString(spawnError.message))) &&
    isNullableNumber(problem.exitCode) &&
    isNullableString(problem.signal) &&
    isNullableNumber(problem.ranForMs) &&
    isString(problem.detectedAt) &&
    typeof problem.consecutiveFailures === 'number' &&
    isString(problem.appVersion) &&
    Array.isArray(problem.lastOutput) &&
    problem.lastOutput.every(isString) &&
    isString(problem.logPath)
  );
}

/**
 * The record a file holds, or `null` when it holds none the GUI can use: a
 * file that is not valid JSON, of another `schemaVersion` or of the wrong
 * shape is treated as empty and later overwritten (§ The record).
 */
export function parseBackgroundProcessRecord(text: string): BackgroundProcessRecord | null {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return null;
  }
  if (typeof value !== 'object' || value === null) return null;
  const record = value as Record<string, unknown>;
  if (record.schemaVersion !== SCHEMA_VERSION) return null;
  if (record.problem !== null && !isProblem(record.problem)) return null;
  if (!isNullableString(record.lastHealthyAt)) return null;
  if (!Array.isArray(record.notified) || !record.notified.every(isString)) return null;
  return {
    schemaVersion: SCHEMA_VERSION,
    problem: record.problem as BackgroundProcessProblem | null,
    lastHealthyAt: record.lastHealthyAt as string | null,
    notified: [...(record.notified as string[])],
  };
}

// ============================================================================
// The status
// ============================================================================

const DIALOG_BUTTONS = ['Copy Details', 'Report Issue', 'Close'] as const;

/**
 * The Background Process's status for one app session: the record, in memory
 * and on disk, and the notification and dialog that read it.
 *
 * Reports are applied in order on one promise chain. The record file is read
 * once, lazily, by the first of them, and written after each.
 */
export class BackgroundProcessStatus {
  /** `<userData>/background-process-status.json`. */
  readonly recordPath: string;
  /** `<userData>/logs/ah-background.log`. */
  readonly logPath: string;

  private readonly appVersion: string;
  private readonly platform: NodeJS.Platform;
  private readonly deps: BackgroundProcessStatusDependencies;
  private record: Promise<BackgroundProcessRecord> | null = null;
  private queue: Promise<void> = Promise.resolve();
  private quitting = false;

  constructor(options: BackgroundProcessStatusOptions) {
    this.recordPath = join(options.userDataDir, BACKGROUND_PROCESS_STATUS_FILE);
    this.logPath = join(options.userDataDir, BACKGROUND_PROCESS_LOG_FILE);
    this.appVersion = options.appVersion;
    this.platform = options.platform;
    this.deps = {
      notify: showNotification,
      focusApp: focusAppWindow,
      showMessageBox: messageBoxOptions => dialog.showMessageBox(messageBoxOptions),
      writeClipboard: text => clipboard.writeText(text),
      openExternal: url => shell.openExternal(url),
      logger: console,
      now: () => new Date(),
      ...options.dependencies,
    };
  }

  /**
   * The app is quitting (`before-quit`). An exit seen from now on is not
   * recorded: at logout the OS ends both processes, and that is not a fault
   * of the Background Process.
   */
  noteQuitting(): void {
    this.quitting = true;
  }

  get isQuitting(): boolean {
    return this.quitting;
  }

  /** Record a problem, then notify once per `<appVersion>|<state>`. Never blocks. */
  recordProblem(report: BackgroundProcessProblemReport): void {
    const detectedAt = localIsoTimestamp(this.deps.now());
    this.enqueue(async () => {
      const lastOutput =
        report.output === undefined
          ? []
          : 'unavailable' in report.output
            ? [`unavailable: ${report.output.unavailable}`]
            : await readLastOutput(this.logPath, report.output.offset);
      const record = await this.loadedRecord();
      const problem: BackgroundProcessProblem = {
        state: report.state,
        expectedPath: report.expectedPath,
        spawnError: report.spawnError ?? null,
        exitCode: report.exitCode ?? null,
        signal: report.signal ?? null,
        ranForMs: report.ranForMs ?? null,
        detectedAt,
        consecutiveFailures: (record.problem?.consecutiveFailures ?? 0) + 1,
        appVersion: this.appVersion,
        lastOutput,
        logPath: this.logPath,
      };
      record.problem = problem;
      const key = `${this.appVersion}|${problem.state}`;
      const notify = !record.notified.includes(key);
      // The key is kept whether or not the OS shows the notification.
      if (notify) record.notified.push(key);
      this.deps.logger.warn(
        `[background] ah-background problem: ${problem.state} (${problem.expectedPath})`,
      );
      await this.persist(record);
      if (notify) this.showNotification(problem);
    });
  }

  /** Record a healthy outcome: the problem is cleared and the count reset. */
  recordHealthy(): void {
    const healthyAt = localIsoTimestamp(this.deps.now());
    this.enqueue(async () => {
      const record = await this.loadedRecord();
      record.problem = null;
      record.lastHealthyAt = healthyAt;
      await this.persist(record);
    });
  }

  /** Resolves once every report made so far has been applied and written. */
  whenIdle(): Promise<void> {
    return this.queue;
  }

  /** The current record (after the reports made so far). */
  async current(): Promise<BackgroundProcessRecord> {
    await this.whenIdle();
    return structuredClone(await this.loadedRecord());
  }

  /**
   * Help → Background Process Status…: an asynchronous message box with the
   * record, and the buttons Copy Details, Report Issue and Close.
   */
  async showDialog(): Promise<void> {
    try {
      const record = await this.current();
      const { message, detail } = backgroundProcessStatusText(record);
      const { response } = await this.deps.showMessageBox({
        type: record.problem ? 'warning' : 'info',
        title: 'Background Process Status',
        message,
        detail,
        buttons: [...DIALOG_BUTTONS],
        defaultId: DIALOG_BUTTONS.indexOf('Close'),
        cancelId: DIALOG_BUTTONS.indexOf('Close'),
        noLink: true,
      });
      if (DIALOG_BUTTONS[response] === 'Copy Details') {
        this.deps.writeClipboard(detail);
      } else if (DIALOG_BUTTONS[response] === 'Report Issue') {
        await this.deps.openExternal(REPORT_ISSUE_URL);
      }
    } catch (error) {
      this.deps.logger.error('[background] could not show the Background Process status:', error);
    }
  }

  private enqueue(operation: () => Promise<void>): void {
    this.queue = this.queue.then(operation).catch(error => {
      this.deps.logger.error('[background] could not record the Background Process status:', error);
    });
  }

  private loadedRecord(): Promise<BackgroundProcessRecord> {
    this.record ??= readFile(this.recordPath, 'utf8').then(
      text => {
        const record = parseBackgroundProcessRecord(text);
        if (!record) {
          this.deps.logger.warn(
            `[background] ignoring an unusable ${BACKGROUND_PROCESS_STATUS_FILE}; it will be overwritten`,
          );
        }
        return record ?? emptyRecord();
      },
      error => {
        if ((error as NodeJS.ErrnoException).code !== 'ENOENT') {
          this.deps.logger.warn(`[background] could not read ${this.recordPath}:`, error);
        }
        return emptyRecord();
      },
    );
    return this.record;
  }

  /**
   * Write the record. Keys of other app versions are dropped on every write.
   * The file is replaced by a rename, so a reader never sees half of it. A
   * failure is logged; the in-memory record still drives this session.
   */
  private async persist(record: BackgroundProcessRecord): Promise<void> {
    record.notified = record.notified.filter(key => key.startsWith(`${this.appVersion}|`));
    const temporary = `${this.recordPath}.${process.pid}.tmp`;
    try {
      await mkdir(dirname(this.recordPath), { recursive: true });
      await writeFile(temporary, `${JSON.stringify(record, null, 2)}\n`, { mode: 0o600 });
      await rename(temporary, this.recordPath);
    } catch (error) {
      this.deps.logger.warn(`[background] could not write ${this.recordPath}:`, error);
    }
  }

  /** Fire and forget; a click opens the status dialog and focuses the app. */
  private showNotification(problem: BackgroundProcessProblem): void {
    const result = this.deps.notify({
      ...backgroundProcessNotificationText(problem, this.platform),
      urgency: 'normal',
      onClick: () => {
        this.deps.focusApp();
        void this.showDialog();
      },
    });
    if (!result.success) {
      this.deps.logger.warn(
        `[background] the Background Process notification was not shown: ${result.error ?? 'unknown error'}`,
      );
    }
  }
}

/**
 * The status for this app session, or `null` for an unpackaged run, which
 * keeps only the console warning (§ Scope). It stops recording exits once the
 * app's `before-quit` has fired.
 */
export function createBackgroundProcessStatus(
  options: {
    isPackaged?: boolean;
    userDataDir?: string;
    appVersion?: string;
    platform?: NodeJS.Platform;
    dependencies?: Partial<BackgroundProcessStatusDependencies>;
  } = {},
): BackgroundProcessStatus | null {
  if (!(options.isPackaged ?? app.isPackaged)) return null;
  const status = new BackgroundProcessStatus({
    userDataDir: options.userDataDir ?? app.getPath('userData'),
    appVersion: options.appVersion ?? appVersionString(app.getVersion(), app.getAppPath()),
    platform: options.platform ?? process.platform,
    dependencies: options.dependencies,
  });
  app.on('before-quit', () => status.noteQuitting());
  return status;
}
