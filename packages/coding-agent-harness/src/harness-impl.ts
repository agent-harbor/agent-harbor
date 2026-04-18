/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Runtime implementation of the Harness interface.
 *
 * This provides the actual implementations of h.run(), h.read(), h.write(),
 * h.say(), h.ask(), h.done(), etc. that the LLM-generated code calls.
 * All operations enforce timeouts and path restrictions.
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import * as childProcess from 'node:child_process';
import { randomUUID } from 'node:crypto';

import type {
  Harness,
  Json,
  RunResult,
  RunOpts,
  StartOpts,
  WriteOpts,
  LsOpts,
  CommonOpts,
  ProcessHandle,
  ProcStatus,
  AskSpec,
  DoneResult,
} from './harness-types.js';
import { enrichedRead } from './file-apis.js';
import { ContextTracker, type ContextFileEntry } from './context-tracker.js';

// =============================================================================
// Constants
// =============================================================================

/** Default timeout for individual operations (30 seconds). */
const DEFAULT_OP_TIMEOUT_MS = 30_000;
/** Maximum timeout for individual operations (5 minutes). */
const MAX_OP_TIMEOUT_MS = 300_000;
/** Default timeout for run commands (2 minutes). */
const DEFAULT_RUN_TIMEOUT_MS = 120_000;

// =============================================================================
// Callbacks for Host Integration
// =============================================================================

/** Callback for user-facing messages (h.say). */
export type SayCallback = (text: string) => Promise<void>;
/** Callback for user questions (h.ask). */
export type AskCallback = (spec: AskSpec) => Promise<string | boolean | string[]>;
/** Callback for context changes (file reads that add to the agent's context). */
export type ContextChangeCallback = (files: ContextFileEntry[]) => void;

// =============================================================================
// HarnessImpl
// =============================================================================

export class HarnessImpl implements Harness {
  readonly task: string;
  readonly root: string;
  state: Record<string, Json>;

  /** The result set by h.done(). Null until done() is called. */
  private _doneResult: DoneResult | null = null;

  /** Active child processes (for cleanup on teardown). */
  private _activeProcesses = new Map<string, childProcess.ChildProcess>();

  /** Callbacks for host integration. */
  private readonly _onSay: SayCallback;
  private readonly _onAsk: AskCallback;
  private readonly _onContextChange: ContextChangeCallback | undefined;

  /** Allowed directory roots for file operations. */
  private readonly _allowedRoots: string[];

  /** Tracks files included in the agent's context window. */
  private _contextTracker: ContextTracker;

  constructor(opts: {
    task: string;
    root: string;
    state?: Record<string, Json>;
    onSay: SayCallback;
    onAsk: AskCallback;
    allowedRoots?: string[];
    onContextChange?: ContextChangeCallback | undefined;
  }) {
    this.task = opts.task;
    this.root = path.resolve(opts.root);
    this.state = opts.state ?? {};
    this._onSay = opts.onSay;
    this._onAsk = opts.onAsk;
    this._allowedRoots = opts.allowedRoots ?? [this.root];
    this._contextTracker = new ContextTracker();
    this._onContextChange = opts.onContextChange;
  }

  /** Whether h.done() has been called. */
  get isDone(): boolean {
    return this._doneResult !== null;
  }

  /** The result from h.done(), or null if not yet called. */
  get doneResult(): DoneResult | null {
    return this._doneResult;
  }

  /** The context tracker for inspecting files in the agent's context. */
  get contextTracker(): ContextTracker {
    return this._contextTracker;
  }

  // ===========================================================================
  // Path validation
  // ===========================================================================

  private resolvePath(p: string): string {
    const resolved = path.resolve(this.root, p);
    const isAllowed = this._allowedRoots.some(
      root => resolved === root || resolved.startsWith(root + path.sep),
    );
    if (!isAllowed) {
      throw new Error(
        `Path access denied: ${p} resolves to ${resolved} which is outside allowed roots`,
      );
    }
    return resolved;
  }

  // ===========================================================================
  // Timeout helper
  // ===========================================================================

  private getTimeout(opts: CommonOpts | undefined, defaultMs: number): number {
    const requested = opts?.timeoutMs ?? defaultMs;
    return Math.min(requested, MAX_OP_TIMEOUT_MS);
  }

  private async withTimeout<T>(promise: Promise<T>, timeoutMs: number, label: string): Promise<T> {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const timeoutPromise = new Promise<never>((_resolve, reject) => {
      timer = setTimeout(
        () => reject(new Error(`${label} timed out after ${timeoutMs}ms`)),
        timeoutMs,
      );
    });
    try {
      return await Promise.race([promise, timeoutPromise]);
    } finally {
      if (timer !== undefined) clearTimeout(timer);
    }
  }

  // ===========================================================================
  // h.run()
  // ===========================================================================

  async run(cmd: string | string[], opts?: RunOpts): Promise<RunResult> {
    const timeoutMs = this.getTimeout(opts, DEFAULT_RUN_TIMEOUT_MS);
    const cwd = opts?.cwd ? this.resolvePath(opts.cwd) : this.root;

    const start = Date.now();
    let proc: childProcess.ChildProcess;

    if (typeof cmd === 'string') {
      proc = childProcess.spawn(cmd, {
        cwd,
        env: { ...process.env, ...opts?.env },
        shell: opts?.shell !== false, // default true for string commands
        stdio: ['pipe', 'pipe', 'pipe'],
      });
    } else {
      const [program, ...args] = cmd;
      if (!program) throw new Error('Empty command array');
      proc = childProcess.spawn(program, args, {
        cwd,
        env: { ...process.env, ...opts?.env },
        shell: opts?.shell ?? false,
        stdio: ['pipe', 'pipe', 'pipe'],
      });
    }

    // Write stdin if provided
    if (opts?.input && proc.stdin) {
      proc.stdin.write(opts.input);
      proc.stdin.end();
    } else if (proc.stdin) {
      proc.stdin.end();
    }

    // Collect output
    let stdout = '';
    let stderr = '';
    proc.stdout?.on('data', (chunk: Buffer) => {
      const text = chunk.toString();
      stdout += text;
      // onStdout/onStderr callbacks are not exposed in the simplified API
      // sent to the LLM (they can't pass functions over JSON-RPC), but
      // we support them for host-side usage.
    });
    proc.stderr?.on('data', (chunk: Buffer) => {
      const text = chunk.toString();
      stderr += text;
    });

    const result = await this.withTimeout(
      new Promise<RunResult>(resolve => {
        proc.on('close', code => {
          resolve({
            ok: code === 0,
            exitCode: code,
            timedOut: false,
            stdout,
            stderr,
            durationMs: Date.now() - start,
          });
        });
        proc.on('error', err => {
          resolve({
            ok: false,
            exitCode: null,
            timedOut: false,
            stdout,
            stderr: stderr + '\n' + String(err),
            durationMs: Date.now() - start,
          });
        });
      }),
      timeoutMs,
      `run(${typeof cmd === 'string' ? cmd : cmd.join(' ')})`,
    ).catch(_err => {
      proc.kill('SIGKILL');
      return {
        ok: false,
        exitCode: null,
        timedOut: true,
        stdout,
        stderr,
        durationMs: Date.now() - start,
      } satisfies RunResult;
    });

    return result;
  }

  // ===========================================================================
  // h.start()
  // ===========================================================================

  async start(cmd: string | string[], opts?: StartOpts): Promise<ProcessHandle> {
    const cwd = opts?.cwd ? this.resolvePath(opts.cwd) : this.root;
    const id = `proc-${randomUUID().slice(0, 8)}`;

    let proc: childProcess.ChildProcess;
    if (typeof cmd === 'string') {
      proc = childProcess.spawn(cmd, {
        cwd,
        env: { ...process.env, ...opts?.env },
        shell: opts?.shell !== false,
        stdio: ['pipe', 'pipe', 'pipe'],
      });
    } else {
      const [program, ...args] = cmd;
      if (!program) throw new Error('Empty command array');
      proc = childProcess.spawn(program, args, {
        cwd,
        env: { ...process.env, ...opts?.env },
        shell: opts?.shell ?? false,
        stdio: ['pipe', 'pipe', 'pipe'],
      });
    }

    this._activeProcesses.set(id, proc);

    let exitCode: number | null = null;
    let exited = false;
    proc.on('close', code => {
      exitCode = code;
      exited = true;
      this._activeProcesses.delete(id);
    });

    const handle: ProcessHandle = {
      id,
      write: async (text: string) => {
        proc.stdin?.write(text);
      },
      wait: async (waitOpts?: CommonOpts) => {
        const timeoutMs = this.getTimeout(waitOpts, DEFAULT_RUN_TIMEOUT_MS);
        let stdout = '';
        let stderr = '';
        proc.stdout?.on('data', (chunk: Buffer) => {
          stdout += chunk.toString();
        });
        proc.stderr?.on('data', (chunk: Buffer) => {
          stderr += chunk.toString();
        });
        const start = Date.now();
        return this.withTimeout(
          new Promise<RunResult>(resolve => {
            if (exited) {
              resolve({
                ok: exitCode === 0,
                exitCode,
                timedOut: false,
                stdout,
                stderr,
                durationMs: Date.now() - start,
              });
              return;
            }
            proc.on('close', code => {
              resolve({
                ok: code === 0,
                exitCode: code,
                timedOut: false,
                stdout,
                stderr,
                durationMs: Date.now() - start,
              });
            });
          }),
          timeoutMs,
          `wait(${id})`,
        ).catch(() => ({
          ok: false,
          exitCode: null,
          timedOut: true,
          stdout,
          stderr,
          durationMs: Date.now() - start,
        }));
      },
      stop: async () => {
        proc.kill('SIGTERM');
      },
      kill: async () => {
        proc.kill('SIGKILL');
      },
      status: async (): Promise<ProcStatus> => ({
        running: !exited,
        exitCode,
        pid: proc.pid ?? null,
      }),
    };

    return handle;
  }

  // ===========================================================================
  // h.read(), h.write(), h.ls()
  // ===========================================================================

  async read(p: string, opts?: CommonOpts): Promise<string> {
    const timeoutMs = this.getTimeout(opts, DEFAULT_OP_TIMEOUT_MS);
    return this.withTimeout(
      enrichedRead(p, {
        workspaceRoot: this.root,
        allowedRoots: this._allowedRoots,
        contextTracker: this._contextTracker,
        onContextChange: this._onContextChange,
      }),
      timeoutMs,
      `read(${p})`,
    );
  }

  async write(p: string, text: string, opts?: WriteOpts): Promise<void> {
    const resolved = this.resolvePath(p);
    const timeoutMs = this.getTimeout(opts, DEFAULT_OP_TIMEOUT_MS);
    // Ensure parent directory exists
    await fs.mkdir(path.dirname(resolved), { recursive: true });
    const flag = opts?.append ? 'a' : 'w';
    return this.withTimeout(fs.writeFile(resolved, text, { flag }), timeoutMs, `write(${p})`);
  }

  async ls(p?: string, opts?: LsOpts): Promise<string[]> {
    const resolved = this.resolvePath(p ?? '.');
    const timeoutMs = this.getTimeout(opts, DEFAULT_OP_TIMEOUT_MS);
    return this.withTimeout(
      (async () => {
        if (opts?.recursive) {
          const entries: string[] = [];
          const walk = async (dir: string, prefix: string) => {
            const items = await fs.readdir(dir, { withFileTypes: true });
            for (const item of items) {
              const rel = prefix ? `${prefix}/${item.name}` : item.name;
              entries.push(rel);
              if (item.isDirectory()) {
                await walk(path.join(dir, item.name), rel);
              }
            }
          };
          await walk(resolved, '');
          return entries;
        } else {
          return fs.readdir(resolved);
        }
      })(),
      timeoutMs,
      `ls(${p ?? '.'})`,
    );
  }

  // ===========================================================================
  // h.say(), h.ask()
  // ===========================================================================

  async say(text: string, _opts?: CommonOpts): Promise<void> {
    await this._onSay(text);
  }

  async ask(spec: AskSpec, _opts?: CommonOpts): Promise<string | boolean | string[]> {
    return this._onAsk(spec);
  }

  // ===========================================================================
  // h.done()
  // ===========================================================================

  done(result: DoneResult): void {
    if (this._doneResult !== null) {
      // Silently ignore duplicate done() calls — the first one wins.
      return;
    }
    this._doneResult = result;
  }

  // ===========================================================================
  // Cleanup
  // ===========================================================================

  /** Kill all active child processes. Called by the host on teardown. */
  async cleanup(): Promise<void> {
    for (const [_id, proc] of this._activeProcesses) {
      try {
        proc.kill('SIGKILL');
      } catch {
        // ignore — process may have already exited
      }
    }
    this._activeProcesses.clear();
  }
}
