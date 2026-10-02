/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Runtime implementation of the ManagerHarness interface.
 *
 * Provides the actual implementations of m.createTask(), m.createSession(),
 * m.subscribeToSession(), m.say(), m.ask(), m.done(), etc. that the
 * LLM-generated code calls. Uses a callback-based design so the host
 * can provide the actual REST/SSE integration.
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';

import {
  enrichedRead,
  ContextTracker,
  type FileApisConfig,
} from '@agent-harbor/coding-agent-harness';

import type {
  Json,
  DoneResult,
  AskSpec,
  CommonOpts,
  WriteOpts,
  LsOpts,
  TaskConfig,
  TaskInfo,
  SessionConfig,
  SessionInfo,
  SessionEvent,
  SessionEventStream,
  SearchResult,
  MemoryFile,
  StatusFile,
  ManagerHarness,
} from './harness-types.js';

// =============================================================================
// Callback Types
// =============================================================================

export type CreateTaskFn = (config: TaskConfig) => Promise<TaskInfo>;
export type CreateSessionFn = (config: SessionConfig) => Promise<SessionInfo>;
export type SubscribeToSessionFn = (
  id: string,
  handler: (event: SessionEvent) => void,
) => { unsubscribe: () => void };
export type SendPromptFn = (sessionId: string, text: string) => Promise<void>;
export type ListSessionsFn = (filters?: {
  taskId?: string;
  status?: string;
}) => Promise<SessionInfo[]>;
export type GetSessionFn = (id: string) => Promise<SessionInfo>;
export type CancelSessionFn = (id: string) => Promise<void>;
export type CreateSnapshotFn = (label?: string) => Promise<{ snapshotId: string }>;
export type SearchSpecsFn = (query: string, limit?: number) => Promise<SearchResult[]>;
export type ReadMemoryFilesFn = () => Promise<MemoryFile[]>;
export type WriteMemoryFileFn = (name: string, content: string) => Promise<void>;
export type SayCallback = (text: string) => Promise<void>;
export type AskCallback = (spec: AskSpec) => Promise<string | boolean | string[]>;

// =============================================================================
// Configuration
// =============================================================================

export interface ManagerHarnessImplConfig {
  task: string;
  root: string;
  state?: Record<string, Json> | undefined;

  // REST API callbacks
  createTask?: CreateTaskFn | undefined;
  createSession?: CreateSessionFn | undefined;
  subscribeToSession?: SubscribeToSessionFn | undefined;
  sendPrompt?: SendPromptFn | undefined;
  listSessions?: ListSessionsFn | undefined;
  getSession?: GetSessionFn | undefined;
  cancelSession?: CancelSessionFn | undefined;
  createSnapshot?: CreateSnapshotFn | undefined;
  searchSpecs?: SearchSpecsFn | undefined;
  readMemoryFiles?: ReadMemoryFilesFn | undefined;
  writeMemoryFile?: WriteMemoryFileFn | undefined;

  // Communication callbacks
  onSay: SayCallback;
  onAsk: AskCallback;

  /** When true, add read/write/ls file APIs with AGENTS.md enrichment. */
  includeFileApis?: boolean | undefined;
  /** Allowed directory roots for file operations (defaults to [root]). */
  allowedRoots?: string[] | undefined;
}

// =============================================================================
// Constants
// =============================================================================

/** Default status file path relative to workspace root. */
const DEFAULT_STATUS_FILE = '.ah/status.org';
/** Default memory directory relative to workspace root. */
const MEMORY_DIR = '.ah/memory';
/** Default timeout for waitForStatus / waitForCompletion (10 minutes). */
const DEFAULT_WAIT_TIMEOUT_MS = 600_000;
/** Maximum timeout for waits (30 minutes). */
const MAX_WAIT_TIMEOUT_MS = 1_800_000;
/** Default timeout for file operations (30 seconds). */
const DEFAULT_OP_TIMEOUT_MS = 30_000;
/** Maximum timeout for file operations (5 minutes). */
const MAX_OP_TIMEOUT_MS = 300_000;

// =============================================================================
// ManagerHarnessImpl
// =============================================================================

export class ManagerHarnessImpl implements ManagerHarness {
  readonly task: string;
  readonly root: string;
  state: Record<string, Json>;

  /** The result set by m.done(). Null until done() is called. */
  private _doneResult: DoneResult | null = null;

  /** Active event stream subscriptions for cleanup. */
  private readonly _activeStreams: Array<{ close: () => void }> = [];

  /** Callbacks for host integration. */
  private readonly _createTask: CreateTaskFn | undefined;
  private readonly _createSession: CreateSessionFn | undefined;
  private readonly _subscribeToSession: SubscribeToSessionFn | undefined;
  private readonly _sendPrompt: SendPromptFn | undefined;
  private readonly _listSessions: ListSessionsFn | undefined;
  private readonly _getSession: GetSessionFn | undefined;
  private readonly _cancelSession: CancelSessionFn | undefined;
  private readonly _createSnapshot: CreateSnapshotFn | undefined;
  private readonly _searchSpecs: SearchSpecsFn | undefined;
  private readonly _readMemoryFiles: ReadMemoryFilesFn | undefined;
  private readonly _writeMemoryFile: WriteMemoryFileFn | undefined;
  private readonly _onSay: SayCallback;
  private readonly _onAsk: AskCallback;

  /** File API support (when includeFileApis is true). */
  private readonly _fileApisEnabled: boolean;
  private readonly _allowedRoots: string[];
  private readonly _contextTracker: ContextTracker | undefined;

  constructor(config: ManagerHarnessImplConfig) {
    this.task = config.task;
    this.root = path.resolve(config.root);
    this.state = config.state ?? {};
    this._createTask = config.createTask;
    this._createSession = config.createSession;
    this._subscribeToSession = config.subscribeToSession;
    this._sendPrompt = config.sendPrompt;
    this._listSessions = config.listSessions;
    this._getSession = config.getSession;
    this._cancelSession = config.cancelSession;
    this._createSnapshot = config.createSnapshot;
    this._searchSpecs = config.searchSpecs;
    this._readMemoryFiles = config.readMemoryFiles;
    this._writeMemoryFile = config.writeMemoryFile;
    this._onSay = config.onSay;
    this._onAsk = config.onAsk;
    this._fileApisEnabled = config.includeFileApis ?? false;
    this._allowedRoots = config.allowedRoots ?? [this.root];

    if (this._fileApisEnabled) {
      this._contextTracker = new ContextTracker();
      this.read = this._readImpl.bind(this);
      this.write = this._writeImpl.bind(this);
      this.ls = this._lsImpl.bind(this);
    }
  }

  /** Whether m.done() has been called. */
  get isDone(): boolean {
    return this._doneResult !== null;
  }

  /** The result from m.done(), or null if not yet called. */
  get doneResult(): DoneResult | null {
    return this._doneResult;
  }

  // ===========================================================================
  // Timeout helper
  // ===========================================================================

  private getTimeout(opts: CommonOpts | undefined, defaultMs: number): number {
    const requested = opts?.timeoutMs ?? defaultMs;
    return Math.min(requested, MAX_WAIT_TIMEOUT_MS);
  }

  // ===========================================================================
  // m.createTask()
  // ===========================================================================

  async createTask(config: TaskConfig): Promise<TaskInfo> {
    if (!this._createTask) {
      throw new Error('createTask callback not provided');
    }
    return this._createTask(config);
  }

  // ===========================================================================
  // m.createSession()
  // ===========================================================================

  async createSession(config: SessionConfig): Promise<SessionInfo> {
    if (!this._createSession) {
      throw new Error('createSession callback not provided');
    }
    return this._createSession(config);
  }

  // ===========================================================================
  // m.subscribeToSession()
  // ===========================================================================

  async subscribeToSession(id: string): Promise<SessionEventStream> {
    if (!this._subscribeToSession) {
      throw new Error('subscribeToSession callback not provided');
    }

    const handlers: Array<(event: SessionEvent) => void> = [];
    let closed = false;

    const { unsubscribe } = this._subscribeToSession(id, (event: SessionEvent) => {
      if (closed) return;
      for (const handler of handlers) {
        handler(event);
      }
    });

    const stream: SessionEventStream = {
      on(handler: (event: SessionEvent) => void): () => void {
        handlers.push(handler);
        return () => {
          const idx = handlers.indexOf(handler);
          if (idx !== -1) {
            handlers.splice(idx, 1);
          }
        };
      },

      waitForStatus: (status: string, opts?: CommonOpts): Promise<void> => {
        const timeoutMs = this.getTimeout(opts, DEFAULT_WAIT_TIMEOUT_MS);
        return new Promise<void>((resolve, reject) => {
          const timer = setTimeout(() => {
            reject(new Error(`waitForStatus("${status}") timed out after ${timeoutMs}ms`));
          }, timeoutMs);

          const unsub = stream.on((event: SessionEvent) => {
            if (event.type === 'status' && event['status'] === status) {
              clearTimeout(timer);
              unsub();
              resolve();
            }
          });
        });
      },

      waitForCompletion: (opts?: CommonOpts): Promise<SessionInfo> => {
        const timeoutMs = this.getTimeout(opts, DEFAULT_WAIT_TIMEOUT_MS);
        return new Promise<SessionInfo>((resolve, reject) => {
          const timer = setTimeout(() => {
            reject(new Error(`waitForCompletion timed out after ${timeoutMs}ms`));
          }, timeoutMs);

          // `stopped` is deliberately absent and always was; `finished` and
          // `reclaimed` are present because a session in either will send this
          // harness nothing further, and `waitForCompletion` would time out.
          const terminalStatuses = new Set([
            'completed',
            'failed',
            'cancelled',
            'finished',
            'reclaimed',
          ]);
          const unsub = stream.on((event: SessionEvent) => {
            const eventStatus = event['status'];
            if (
              (event.type === 'status' || event.type === 'done' || event.type === 'error') &&
              typeof eventStatus === 'string' &&
              terminalStatuses.has(eventStatus)
            ) {
              clearTimeout(timer);
              unsub();
              resolve(
                (event['session'] as SessionInfo) ?? {
                  id,
                  status: eventStatus,
                  prompt: '',
                },
              );
            }
          });
        });
      },

      close(): void {
        closed = true;
        handlers.length = 0;
        unsubscribe();
      },
    };

    this._activeStreams.push(stream);
    return stream;
  }

  // ===========================================================================
  // m.sendPrompt()
  // ===========================================================================

  async sendPrompt(sessionId: string, text: string): Promise<void> {
    if (!this._sendPrompt) {
      throw new Error('sendPrompt callback not provided');
    }
    return this._sendPrompt(sessionId, text);
  }

  // ===========================================================================
  // m.listSessions()
  // ===========================================================================

  async listSessions(filters?: { taskId?: string; status?: string }): Promise<SessionInfo[]> {
    if (!this._listSessions) {
      throw new Error('listSessions callback not provided');
    }
    return this._listSessions(filters);
  }

  // ===========================================================================
  // m.getSession()
  // ===========================================================================

  async getSession(id: string): Promise<SessionInfo> {
    if (!this._getSession) {
      throw new Error('getSession callback not provided');
    }
    return this._getSession(id);
  }

  // ===========================================================================
  // m.cancelSession()
  // ===========================================================================

  async cancelSession(id: string): Promise<void> {
    if (!this._cancelSession) {
      throw new Error('cancelSession callback not provided');
    }
    return this._cancelSession(id);
  }

  // ===========================================================================
  // m.createSnapshot()
  // ===========================================================================

  async createSnapshot(label?: string): Promise<{ snapshotId: string }> {
    if (this._createSnapshot) {
      return this._createSnapshot(label);
    }
    // Stub: return a synthetic snapshot ID
    const snapshotId = `snapshot-${Date.now()}-${label ?? 'unnamed'}`;
    return { snapshotId };
  }

  // ===========================================================================
  // m.createBranch()
  // ===========================================================================

  async createBranch(fromSnapshot: string, sessionConfig?: SessionConfig): Promise<SessionInfo> {
    if (!this._createSession) {
      throw new Error('createSession callback not provided (needed for createBranch)');
    }
    const config: SessionConfig = {
      prompt: sessionConfig?.prompt ?? `Branch from snapshot ${fromSnapshot}`,
      taskId: sessionConfig?.taskId,
      agent: sessionConfig?.agent,
      role: sessionConfig?.role,
      workingCopyMode: sessionConfig?.workingCopyMode ?? 'snapshot',
      labels: {
        ...sessionConfig?.labels,
        fromSnapshot,
      },
    };
    return this._createSession(config);
  }

  // ===========================================================================
  // m.readStatusFile()
  // ===========================================================================

  async readStatusFile(filePath?: string): Promise<StatusFile> {
    const resolvedPath = path.resolve(this.root, filePath ?? DEFAULT_STATUS_FILE);
    try {
      const content = await fs.readFile(resolvedPath, 'utf-8');
      return { content };
    } catch (err: unknown) {
      if (
        err instanceof Error &&
        'code' in err &&
        (err as NodeJS.ErrnoException).code === 'ENOENT'
      ) {
        return { content: '' };
      }
      throw err;
    }
  }

  // ===========================================================================
  // m.writeStatusFile()
  // ===========================================================================

  async writeStatusFile(content: string, filePath?: string): Promise<void> {
    const resolvedPath = path.resolve(this.root, filePath ?? DEFAULT_STATUS_FILE);
    await fs.mkdir(path.dirname(resolvedPath), { recursive: true });
    await fs.writeFile(resolvedPath, content, 'utf-8');
  }

  // ===========================================================================
  // m.searchSpecs()
  // ===========================================================================

  async searchSpecs(query: string, limit?: number): Promise<SearchResult[]> {
    if (this._searchSpecs) {
      return this._searchSpecs(query, limit);
    }
    // Fallback: no search available
    return [];
  }

  // ===========================================================================
  // m.readMemoryFiles()
  // ===========================================================================

  async readMemoryFiles(): Promise<MemoryFile[]> {
    if (this._readMemoryFiles) {
      return this._readMemoryFiles();
    }
    // Fallback: read from disk
    const memoryDir = path.resolve(this.root, MEMORY_DIR);
    try {
      const entries = await fs.readdir(memoryDir);
      const files: MemoryFile[] = [];
      for (const entry of entries) {
        if (entry.endsWith('.md')) {
          const content = await fs.readFile(path.join(memoryDir, entry), 'utf-8');
          files.push({ name: entry, content });
        }
      }
      return files;
    } catch (err: unknown) {
      if (
        err instanceof Error &&
        'code' in err &&
        (err as NodeJS.ErrnoException).code === 'ENOENT'
      ) {
        return [];
      }
      throw err;
    }
  }

  // ===========================================================================
  // m.writeMemoryFile()
  // ===========================================================================

  async writeMemoryFile(name: string, content: string): Promise<void> {
    if (this._writeMemoryFile) {
      return this._writeMemoryFile(name, content);
    }
    // Fallback: write to disk
    const memoryDir = path.resolve(this.root, MEMORY_DIR);
    await fs.mkdir(memoryDir, { recursive: true });
    await fs.writeFile(path.join(memoryDir, name), content, 'utf-8');
  }

  // ===========================================================================
  // m.read(), m.write(), m.ls() — optional file APIs
  // ===========================================================================

  /** Optional file read — assigned in constructor when includeFileApis is true. */
  read?: (p: string, opts?: CommonOpts) => Promise<string>;
  /** Optional file write — assigned in constructor when includeFileApis is true. */
  write?: (p: string, text: string, opts?: WriteOpts) => Promise<void>;
  /** Optional directory list — assigned in constructor when includeFileApis is true. */
  ls?: (p?: string, opts?: LsOpts) => Promise<string[]>;

  /** The context tracker for inspecting files in the agent's context. */
  get contextTracker(): ContextTracker | undefined {
    return this._contextTracker;
  }

  private _resolvePath(p: string): string {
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

  private _getFileTimeout(opts: CommonOpts | undefined, defaultMs: number): number {
    const requested = opts?.timeoutMs ?? defaultMs;
    return Math.min(requested, MAX_OP_TIMEOUT_MS);
  }

  private async _withFileTimeout<T>(
    promise: Promise<T>,
    timeoutMs: number,
    label: string,
  ): Promise<T> {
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

  private async _readImpl(p: string, opts?: CommonOpts): Promise<string> {
    const timeoutMs = this._getFileTimeout(opts, DEFAULT_OP_TIMEOUT_MS);
    const fileApisConfig: FileApisConfig = {
      workspaceRoot: this.root,
      allowedRoots: this._allowedRoots,
      contextTracker: this._contextTracker!,
    };
    return this._withFileTimeout(enrichedRead(p, fileApisConfig), timeoutMs, `read(${p})`);
  }

  private async _writeImpl(p: string, text: string, opts?: WriteOpts): Promise<void> {
    const resolved = this._resolvePath(p);
    const timeoutMs = this._getFileTimeout(opts, DEFAULT_OP_TIMEOUT_MS);
    await fs.mkdir(path.dirname(resolved), { recursive: true });
    const flag = opts?.append ? 'a' : 'w';
    return this._withFileTimeout(fs.writeFile(resolved, text, { flag }), timeoutMs, `write(${p})`);
  }

  private async _lsImpl(p?: string, opts?: LsOpts): Promise<string[]> {
    const resolved = this._resolvePath(p ?? '.');
    const timeoutMs = this._getFileTimeout(opts, DEFAULT_OP_TIMEOUT_MS);
    return this._withFileTimeout(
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
  // m.say(), m.ask()
  // ===========================================================================

  async say(text: string, _opts?: CommonOpts): Promise<void> {
    await this._onSay(text);
  }

  async ask(spec: AskSpec, _opts?: CommonOpts): Promise<string | boolean | string[]> {
    return this._onAsk(spec);
  }

  // ===========================================================================
  // m.done()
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

  /** Close all active event streams. Called by the host on teardown. */
  async cleanup(): Promise<void> {
    for (const stream of this._activeStreams) {
      stream.close();
    }
    this._activeStreams.length = 0;
  }
}
