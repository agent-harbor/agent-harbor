/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Parent-link supervision for Electron automation mode.
 *
 * In `--automation-mode` the Electron main process is a child of the `ah` CLI
 * and speaks newline-delimited JSON-RPC over its stdin/stdout. When the parent
 * dies (SIGKILL, Ctrl-C, crash) the child must notice and exit; otherwise it is
 * re-parented to init/launchd and lingers with its browser sessions open.
 *
 * Three failure modes made that happen:
 *
 * 1. Writing to stdout/stderr after the reader is gone fails asynchronously
 *    with `EPIPE`, reported as an `'error'` event on the stream. With no
 *    listener Node turns it into an uncaught exception, and Electron reacts to
 *    an uncaught exception in the main process by showing a *modal* "A
 *    JavaScript error occurred in the main process" dialog that blocks the
 *    event loop forever — so the process never reaches `app.quit()`.
 * 2. The stdin-EOF shutdown path itself wrote a `shutdown` notification to the
 *    dead stdout, triggering (1).
 * 3. Closing browser sessions during shutdown can stall, and nothing bounded it.
 *
 * {@link AutomationStdioLink} owns the protocol streams: it swallows broken-pipe
 * errors (treating them as "parent gone"), drops writes once the parent is gone,
 * and polls the parent pid as a watchdog for cases where stdin does not close
 * promptly. {@link installAutomationCrashHandlers} replaces Electron's modal
 * dialog with logging plus a non-zero exit.
 *
 * This module has no Electron dependency so it can be unit-tested in plain Node.
 *
 * @see https://nodejs.org/api/process.html#a-note-on-process-io
 * @see https://nodejs.org/api/process.html#event-uncaughtexception
 * @see https://www.electronjs.org/docs/latest/api/app#appexitexitcode
 */

import { appendFileSync, mkdirSync } from 'fs';
import { dirname } from 'path';

/** The subset of a writable stdio stream this module relies on. */
export interface StdioStream {
  write(chunk: string): boolean;
  on(event: 'error', listener: (error: Error) => void): unknown;
  off(event: 'error', listener: (error: Error) => void): unknown;
}

/** Callback invoked once when the parent is detected to be gone. */
export type ParentGoneListener = (reason: string) => void;

export interface AutomationStdioLinkOptions {
  /**
   * Accessor for the protocol output stream (default `process.stdout`). It is
   * resolved on every write, so code that patches `process.stdout.write` (tests)
   * still observes the output.
   */
  stdout?: () => StdioStream;
  /** Accessor for the diagnostics stream (default `process.stderr`). */
  stderr?: () => StdioStream;
  /** Current parent pid (default `process.ppid`). */
  getParentPid?: () => number;
  /** Whether a pid still names a live process (default: `process.kill(pid, 0)`). */
  isProcessAlive?: (pid: number) => boolean;
  /**
   * Parent-liveness poll interval in milliseconds; `0` disables the watchdog.
   * Default {@link DEFAULT_PARENT_WATCHDOG_INTERVAL_MS}.
   */
  watchdogIntervalMs?: number;
}

/** How often the parent-liveness watchdog polls by default. */
export const DEFAULT_PARENT_WATCHDOG_INTERVAL_MS = 1000;

/**
 * Error codes that mean "the other end of the pipe is gone", as opposed to a
 * programming error. `EOF` is what libuv reports for a closed pipe on Windows;
 * the `ERR_STREAM_*` codes are raised for writes after Node already destroyed
 * the stream because of an earlier broken-pipe error.
 */
const BROKEN_PIPE_CODES = new Set([
  'EPIPE',
  'ECONNRESET',
  'EOF',
  'ERR_STREAM_DESTROYED',
  'ERR_STREAM_WRITE_AFTER_END',
]);

/** Whether an error reports that a stdio peer closed its end of the pipe. */
export function isBrokenPipeError(error: unknown): boolean {
  if (typeof error !== 'object' || error === null) {
    return false;
  }
  const code = (error as { code?: unknown }).code;
  return typeof code === 'string' && BROKEN_PIPE_CODES.has(code);
}

function defaultIsProcessAlive(pid: number): boolean {
  try {
    // Signal 0 performs the existence/permission check without delivering a
    // signal. EPERM means the pid exists but belongs to someone else.
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === 'EPERM';
  }
}

/**
 * Owns the automation-mode stdio protocol link to the parent process.
 *
 * Lifecycle: construct, {@link attach} once the process is ready to serve, and
 * subscribe with {@link onParentGone}. All protocol output must go through
 * {@link writeLine} so it is dropped (instead of raising `EPIPE`) once the
 * parent is gone.
 */
export class AutomationStdioLink {
  private readonly stdout: () => StdioStream;
  private readonly stderr: () => StdioStream;
  private readonly getParentPid: () => number;
  private readonly isProcessAlive: (pid: number) => boolean;
  private readonly watchdogIntervalMs: number;

  private readonly listeners = new Set<ParentGoneListener>();
  private goneReason: string | null = null;
  private stderrBroken = false;
  private attached: { stdout: StdioStream; stderr: StdioStream } | null = null;
  private watchdog: ReturnType<typeof setInterval> | null = null;
  private initialParentPid: number | null = null;

  private readonly onStdoutError = (error: Error): void => {
    this.handleStreamError('stdout', error);
  };

  private readonly onStderrError = (error: Error): void => {
    this.stderrBroken = true;
    this.handleStreamError('stderr', error);
  };

  constructor(options: AutomationStdioLinkOptions = {}) {
    this.stdout = options.stdout ?? (() => process.stdout);
    this.stderr = options.stderr ?? (() => process.stderr);
    this.getParentPid = options.getParentPid ?? (() => process.ppid);
    this.isProcessAlive = options.isProcessAlive ?? defaultIsProcessAlive;
    this.watchdogIntervalMs = options.watchdogIntervalMs ?? DEFAULT_PARENT_WATCHDOG_INTERVAL_MS;
  }

  /**
   * Install the stream `'error'` listeners and start the parent watchdog.
   * Idempotent. The parent pid is captured here, so call it from the process
   * whose parent is the protocol peer.
   */
  attach(): void {
    if (this.attached) {
      return;
    }
    const stdout = this.stdout();
    const stderr = this.stderr();
    stdout.on('error', this.onStdoutError);
    stderr.on('error', this.onStderrError);
    this.attached = { stdout, stderr };

    const parentPid = this.getParentPid();
    // A parent pid of 0/1 means we were started by (or already re-parented to)
    // init/launchd: there is no parent to supervise.
    if (this.watchdogIntervalMs > 0 && parentPid > 1 && this.goneReason === null) {
      this.initialParentPid = parentPid;
      this.watchdog = setInterval(() => this.checkParent(), this.watchdogIntervalMs);
      // The watchdog alone must never keep a process alive.
      this.watchdog.unref?.();
    }
  }

  /** Remove the stream listeners and stop the watchdog. */
  detach(): void {
    this.stopWatchdog();
    if (this.attached) {
      this.attached.stdout.off('error', this.onStdoutError);
      this.attached.stderr.off('error', this.onStderrError);
      this.attached = null;
    }
  }

  /** Whether the parent has been detected as gone. */
  isParentGone(): boolean {
    return this.goneReason !== null;
  }

  /** Why the parent is considered gone, or `null` while it is alive. */
  get parentGoneReason(): string | null {
    return this.goneReason;
  }

  /**
   * Subscribe to the parent-gone event. A listener added after the event fired
   * is invoked on the next microtask. Returns an unsubscribe function.
   */
  onParentGone(listener: ParentGoneListener): () => void {
    this.listeners.add(listener);
    const reason = this.goneReason;
    if (reason !== null) {
      queueMicrotask(() => {
        if (this.listeners.has(listener)) {
          listener(reason);
        }
      });
    }
    return () => {
      this.listeners.delete(listener);
    };
  }

  /**
   * Record that the parent is gone and notify subscribers exactly once.
   * Subsequent protocol writes are dropped.
   */
  markParentGone(reason: string): void {
    if (this.goneReason !== null) {
      return;
    }
    this.goneReason = reason;
    this.stopWatchdog();
    this.writeDiagnostic(`[AutomationStdioLink] parent gone: ${reason}`);
    for (const listener of Array.from(this.listeners)) {
      try {
        listener(reason);
      } catch (error) {
        this.writeDiagnostic(
          `[AutomationStdioLink] parent-gone listener failed: ${formatError(error)}`,
        );
      }
    }
  }

  /**
   * Write one protocol line (a newline is appended) to stdout.
   *
   * @returns `false` when the line was dropped because the parent is gone.
   */
  writeLine(line: string): boolean {
    if (this.goneReason !== null) {
      return false;
    }
    try {
      this.stdout().write(`${line}\n`);
      return true;
    } catch (error) {
      if (isBrokenPipeError(error)) {
        this.markParentGone(`stdout write failed (${errorCode(error)})`);
        return false;
      }
      throw error;
    }
  }

  /**
   * Best-effort diagnostic line on stderr. Never throws; silently drops the
   * text once stderr is known to be broken.
   *
   * @returns whether the text was handed to the stream.
   */
  writeDiagnostic(text: string): boolean {
    if (this.stderrBroken) {
      return false;
    }
    try {
      this.stderr().write(`${text}\n`);
      return true;
    } catch {
      this.stderrBroken = true;
      return false;
    }
  }

  /**
   * One watchdog tick: the parent is gone when we were re-parented (POSIX
   * re-parents orphans to init/a subreaper) or the original parent pid no
   * longer exists (Windows does not re-parent). Public for tests.
   */
  checkParent(): void {
    const initial = this.initialParentPid;
    if (initial === null || this.goneReason !== null) {
      return;
    }
    const current = this.getParentPid();
    if (current !== initial) {
      this.markParentGone(`parent pid ${initial} exited (re-parented to ${current})`);
      return;
    }
    if (!this.isProcessAlive(initial)) {
      this.markParentGone(`parent pid ${initial} no longer exists`);
    }
  }

  private handleStreamError(stream: 'stdout' | 'stderr', error: Error): void {
    if (isBrokenPipeError(error)) {
      this.markParentGone(`${stream} pipe closed (${errorCode(error)})`);
      return;
    }
    // Any other stdio failure also leaves us without a usable protocol channel.
    this.markParentGone(`${stream} error: ${formatError(error)}`);
  }

  private stopWatchdog(): void {
    if (this.watchdog !== null) {
      clearInterval(this.watchdog);
      this.watchdog = null;
    }
  }
}

/** Minimal `process`-like event target used by {@link installAutomationCrashHandlers}. */
export interface CrashHandlerProcess {
  on(event: 'uncaughtException', listener: (error: Error, origin: string) => void): unknown;
  on(event: 'unhandledRejection', listener: (reason: unknown) => void): unknown;
  off(event: 'uncaughtException', listener: (error: Error, origin: string) => void): unknown;
  off(event: 'unhandledRejection', listener: (reason: unknown) => void): unknown;
}

export interface AutomationCrashHandlerOptions {
  /** The protocol link; broken-pipe exceptions are routed to it. */
  link: AutomationStdioLink;
  /** Terminates the process (production: Electron's `app.exit`). */
  exit: (code: number) => void;
  /**
   * File that receives a copy of every logged error; `null` disables it. A
   * function is resolved per log call, so handlers can be installed before the
   * log location (the automation profile's userData) is known.
   */
  logFilePath?: string | null | (() => string | null);
  /** Event target to install on (default `process`). */
  proc?: CrashHandlerProcess;
  /** Clock for log timestamps (tests). */
  now?: () => Date;
}

/** Exit code used when automation mode terminates on an uncaught exception. */
export const AUTOMATION_UNCAUGHT_EXCEPTION_EXIT_CODE = 70; // EX_SOFTWARE

/**
 * Replace Electron's modal "uncaught exception" dialog with logging and exit,
 * for the headless automation process (nobody can click a dialog there).
 *
 * - A broken-pipe exception marks the parent as gone; the link's subscribers
 *   own the (graceful, time-bounded) shutdown, so we do not exit here.
 * - Any other uncaught exception is logged to stderr and `logFilePath` and the
 *   process exits with {@link AUTOMATION_UNCAUGHT_EXCEPTION_EXIT_CODE}.
 * - Unhandled promise rejections are logged but do not terminate: Electron's
 *   main process historically only warned for them, and browser-automation
 *   code (Playwright page events) produces benign late rejections; killing the
 *   whole automation host for one would be a regression.
 *
 * Installing an `uncaughtException` listener is what suppresses Electron's
 * dialog: Electron only shows it when no listener is registered.
 *
 * @returns a function that uninstalls the handlers.
 */
export function installAutomationCrashHandlers(options: AutomationCrashHandlerOptions): () => void {
  const proc: CrashHandlerProcess = options.proc ?? process;
  const now = options.now ?? (() => new Date());
  const resolveLogFilePath = (): string | null => {
    const configured = options.logFilePath ?? null;
    return typeof configured === 'function' ? configured() : configured;
  };
  let exiting = false;

  const log = (text: string): void => {
    options.link.writeDiagnostic(text);
    let logFilePath: string | null = null;
    try {
      logFilePath = resolveLogFilePath();
    } catch {
      logFilePath = null;
    }
    if (logFilePath !== null) {
      try {
        mkdirSync(dirname(logFilePath), { recursive: true });
        appendFileSync(logFilePath, `${now().toISOString()} pid=${process.pid} ${text}\n`, {
          mode: 0o600,
        });
      } catch {
        // Logging must never turn into a second failure.
      }
    }
  };

  const onUncaughtException = (error: Error, origin: string): void => {
    if (isBrokenPipeError(error)) {
      log(`[automation] stdio broken pipe (${errorCode(error)}); treating parent as gone`);
      options.link.markParentGone(`uncaught ${errorCode(error)}`);
      return;
    }
    log(`[automation] uncaught exception (${origin}): ${formatErrorWithStack(error)}`);
    if (exiting) {
      return;
    }
    exiting = true;
    options.exit(AUTOMATION_UNCAUGHT_EXCEPTION_EXIT_CODE);
  };

  const onUnhandledRejection = (reason: unknown): void => {
    log(`[automation] unhandled promise rejection: ${formatErrorWithStack(reason)}`);
  };

  proc.on('uncaughtException', onUncaughtException);
  proc.on('unhandledRejection', onUnhandledRejection);
  return () => {
    proc.off('uncaughtException', onUncaughtException);
    proc.off('unhandledRejection', onUnhandledRejection);
  };
}

/**
 * Arm a hard-exit fallback for a graceful shutdown that may hang (e.g. a
 * browser session that never finishes closing). The timer is `unref`'d so it
 * never keeps an otherwise finished process alive.
 *
 * @returns a function that disarms the fallback.
 */
export function armShutdownDeadline(timeoutMs: number, onDeadline: () => void): () => void {
  const timer = setTimeout(onDeadline, timeoutMs);
  timer.unref?.();
  return () => clearTimeout(timer);
}

function errorCode(error: unknown): string {
  const code = (error as { code?: unknown } | null)?.code;
  return typeof code === 'string' ? code : 'unknown';
}

function formatError(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function formatErrorWithStack(error: unknown): string {
  if (error instanceof Error) {
    return error.stack ?? `${error.name}: ${error.message}`;
  }
  return String(error);
}
