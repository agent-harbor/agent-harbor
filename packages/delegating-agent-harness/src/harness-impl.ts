/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Runtime implementation of the DelegatingHarness interface.
 *
 * Provides the actual implementations of d.spawnAgent(), d.waitForAgent(),
 * d.say(), d.ask(), d.done(), etc. that the LLM-generated code calls.
 * Uses a callback-based design for session management so the host can
 * provide the actual REST/SSE integration.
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
  SubAgentConfig,
  SubAgentHandle,
  SubAgentResult,
  SubAgentProgress,
  SubAgentStatus,
  DelegatingHarness,
} from './harness-types.js';

// =============================================================================
// Callback Types
// =============================================================================

export type CreateSessionFn = (config: SubAgentConfig) => Promise<{ sessionId: string }>;
export type SubscribeToSessionFn = (
  sessionId: string,
  handler: (event: unknown) => void,
) => () => void;
export type CancelSessionFn = (sessionId: string) => Promise<void>;
export type SayCallback = (text: string) => Promise<void>;
export type AskCallback = (spec: AskSpec) => Promise<string | boolean | string[]>;

// =============================================================================
// Configuration
// =============================================================================

export interface DelegatingHarnessImplConfig {
  task: string;
  root: string;
  state?: Record<string, Json> | undefined;
  createSession: CreateSessionFn;
  subscribeToSession: SubscribeToSessionFn;
  cancelSession: CancelSessionFn;
  onSay: SayCallback;
  onAsk: AskCallback;
  /** When true, add read/write/ls file APIs with AGENTS.md enrichment. */
  includeFileApis?: boolean | undefined;
  /** Allowed directory roots for file operations (defaults to [root]). */
  allowedRoots?: string[] | undefined;
}

// =============================================================================
// Internal Sub-Agent Tracking
// =============================================================================

interface TrackedAgent {
  id: string;
  task: string;
  status: SubAgentStatus;
  lastMessage?: string | undefined;
  turnsCompleted: number;
  reports: Record<string, Json[]>;
  result: DoneResult | null;
  error?: string | undefined;
  startTime: number;
  unsubscribe: (() => void) | null;
  /** Resolvers waiting for this agent to complete. */
  completionWaiters: Array<{
    resolve: (result: SubAgentResult) => void;
    reject: (err: Error) => void;
  }>;
}

// =============================================================================
// Constants
// =============================================================================

/** Default timeout for waitForAgent (10 minutes). */
const DEFAULT_WAIT_TIMEOUT_MS = 600_000;
/** Maximum timeout for waits (30 minutes). */
const MAX_WAIT_TIMEOUT_MS = 1_800_000;
/** Default timeout for file operations (30 seconds). */
const DEFAULT_OP_TIMEOUT_MS = 30_000;
/** Maximum timeout for file operations (5 minutes). */
const MAX_OP_TIMEOUT_MS = 300_000;

// =============================================================================
// DelegatingHarnessImpl
// =============================================================================

export class DelegatingHarnessImpl implements DelegatingHarness {
  readonly task: string;
  readonly root: string;
  state: Record<string, Json>;

  /** The result set by d.done(). Null until done() is called. */
  private _doneResult: DoneResult | null = null;

  /** Active sub-agents tracked by session ID. */
  private readonly _agents = new Map<string, TrackedAgent>();

  /** Callbacks for host integration. */
  private readonly _createSession: CreateSessionFn;
  private readonly _subscribeToSession: SubscribeToSessionFn;
  private readonly _cancelSession: CancelSessionFn;
  private readonly _onSay: SayCallback;
  private readonly _onAsk: AskCallback;

  /** File API support (when includeFileApis is true). */
  private readonly _fileApisEnabled: boolean;
  private readonly _allowedRoots: string[];
  private readonly _contextTracker: ContextTracker | undefined;

  constructor(config: DelegatingHarnessImplConfig) {
    this.task = config.task;
    this.root = path.resolve(config.root);
    this.state = config.state ?? {};
    this._createSession = config.createSession;
    this._subscribeToSession = config.subscribeToSession;
    this._cancelSession = config.cancelSession;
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

  /** Whether d.done() has been called. */
  get isDone(): boolean {
    return this._doneResult !== null;
  }

  /** The result from d.done(), or null if not yet called. */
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
  // d.spawnAgent()
  // ===========================================================================

  async spawnAgent(config: SubAgentConfig): Promise<SubAgentHandle> {
    const { sessionId } = await this._createSession(config);

    const agent: TrackedAgent = {
      id: sessionId,
      task: config.task,
      status: 'spawning',
      turnsCompleted: 0,
      reports: {},
      result: null,
      startTime: Date.now(),
      unsubscribe: null,
      completionWaiters: [],
    };

    this._agents.set(sessionId, agent);

    // Subscribe to session events
    const unsubscribe = this._subscribeToSession(sessionId, (event: unknown) => {
      this.handleAgentEvent(sessionId, event);
    });
    agent.unsubscribe = unsubscribe;
    agent.status = 'running';

    return {
      id: sessionId,
      status: agent.status,
      task: config.task,
    };
  }

  // ===========================================================================
  // d.waitForAgent()
  // ===========================================================================

  async waitForAgent(id: string, opts?: CommonOpts): Promise<SubAgentResult> {
    const agent = this._agents.get(id);
    if (!agent) {
      throw new Error(`Unknown sub-agent: ${id}`);
    }

    // If already completed, return immediately
    if (agent.status === 'completed' || agent.status === 'failed' || agent.status === 'cancelled') {
      return this.buildResult(agent);
    }

    // Wait for completion with timeout
    const timeoutMs = this.getTimeout(opts, DEFAULT_WAIT_TIMEOUT_MS);

    return new Promise<SubAgentResult>((resolve, reject) => {
      const timer = setTimeout(() => {
        // Remove this waiter
        const idx = agent.completionWaiters.findIndex(w => w.resolve === resolve);
        if (idx !== -1) {
          agent.completionWaiters.splice(idx, 1);
        }
        reject(new Error(`waitForAgent(${id}) timed out after ${timeoutMs}ms`));
      }, timeoutMs);

      agent.completionWaiters.push({
        resolve: (result: SubAgentResult) => {
          clearTimeout(timer);
          resolve(result);
        },
        reject: (err: Error) => {
          clearTimeout(timer);
          reject(err);
        },
      });
    });
  }

  // ===========================================================================
  // d.waitForAll()
  // ===========================================================================

  async waitForAll(ids: string[], opts?: CommonOpts): Promise<Map<string, SubAgentResult>> {
    const results = await Promise.all(ids.map(id => this.waitForAgent(id, opts)));
    const resultMap = new Map<string, SubAgentResult>();
    for (let i = 0; i < ids.length; i++) {
      const id = ids[i];
      const result = results[i];
      if (id !== undefined && result !== undefined) {
        resultMap.set(id, result);
      }
    }
    return resultMap;
  }

  // ===========================================================================
  // d.waitForAny()
  // ===========================================================================

  async waitForAny(
    ids: string[],
    opts?: CommonOpts,
  ): Promise<{ id: string; result: SubAgentResult }> {
    return Promise.race(
      ids.map(async id => {
        const result = await this.waitForAgent(id, opts);
        return { id, result };
      }),
    );
  }

  // ===========================================================================
  // d.getAgentStatus()
  // ===========================================================================

  async getAgentStatus(id: string): Promise<SubAgentProgress> {
    const agent = this._agents.get(id);
    if (!agent) {
      throw new Error(`Unknown sub-agent: ${id}`);
    }

    let reportsReceived = 0;
    for (const entries of Object.values(agent.reports)) {
      reportsReceived += entries.length;
    }

    return {
      status: agent.status,
      lastMessage: agent.lastMessage,
      turnsCompleted: agent.turnsCompleted,
      reportsReceived,
    };
  }

  // ===========================================================================
  // d.cancelAgent()
  // ===========================================================================

  async cancelAgent(id: string): Promise<void> {
    const agent = this._agents.get(id);
    if (!agent) {
      throw new Error(`Unknown sub-agent: ${id}`);
    }

    await this._cancelSession(id);
    agent.status = 'cancelled';
    agent.unsubscribe?.();
    agent.unsubscribe = null;

    // Notify waiters
    this.notifyWaiters(agent);
  }

  // ===========================================================================
  // d.read(), d.write(), d.ls() — optional file APIs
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

  private async _withTimeout<T>(promise: Promise<T>, timeoutMs: number, label: string): Promise<T> {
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
    return this._withTimeout(enrichedRead(p, fileApisConfig), timeoutMs, `read(${p})`);
  }

  private async _writeImpl(p: string, text: string, opts?: WriteOpts): Promise<void> {
    const resolved = this._resolvePath(p);
    const timeoutMs = this._getFileTimeout(opts, DEFAULT_OP_TIMEOUT_MS);
    await fs.mkdir(path.dirname(resolved), { recursive: true });
    const flag = opts?.append ? 'a' : 'w';
    return this._withTimeout(fs.writeFile(resolved, text, { flag }), timeoutMs, `write(${p})`);
  }

  private async _lsImpl(p?: string, opts?: LsOpts): Promise<string[]> {
    const resolved = this._resolvePath(p ?? '.');
    const timeoutMs = this._getFileTimeout(opts, DEFAULT_OP_TIMEOUT_MS);
    return this._withTimeout(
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
  // d.say(), d.ask()
  // ===========================================================================

  async say(text: string, _opts?: CommonOpts): Promise<void> {
    await this._onSay(text);
  }

  async ask(spec: AskSpec, _opts?: CommonOpts): Promise<string | boolean | string[]> {
    return this._onAsk(spec);
  }

  // ===========================================================================
  // d.done()
  // ===========================================================================

  done(result: DoneResult): void {
    if (this._doneResult !== null) {
      // Silently ignore duplicate done() calls — the first one wins.
      return;
    }
    this._doneResult = result;
  }

  // ===========================================================================
  // Event Handling
  // ===========================================================================

  private handleAgentEvent(sessionId: string, event: unknown): void {
    const agent = this._agents.get(sessionId);
    if (!agent) return;

    // Parse event — the shape depends on the SSE protocol, but we handle
    // common patterns here. The host's subscribeToSession can normalize
    // events before passing them to us.
    if (!event || typeof event !== 'object') return;

    const evt = event as Record<string, unknown>;

    switch (evt['type']) {
      case 'status':
        if (typeof evt['message'] === 'string') {
          agent.lastMessage = evt['message'];
        }
        break;

      case 'turn_complete':
        agent.turnsCompleted++;
        break;

      case 'report': {
        const name = evt['name'];
        const data = evt['data'];
        if (typeof name === 'string' && data !== undefined) {
          if (!agent.reports[name]) {
            agent.reports[name] = [];
          }
          agent.reports[name].push(data as Json);
        }
        break;
      }

      case 'done': {
        agent.status = 'completed';
        if (evt['result'] && typeof evt['result'] === 'object') {
          agent.result = evt['result'] as DoneResult;
        }
        agent.unsubscribe?.();
        agent.unsubscribe = null;
        this.notifyWaiters(agent);
        break;
      }

      case 'error': {
        agent.status = 'failed';
        agent.error = typeof evt['message'] === 'string' ? evt['message'] : 'Unknown error';
        agent.unsubscribe?.();
        agent.unsubscribe = null;
        this.notifyWaiters(agent);
        break;
      }
    }
  }

  // ===========================================================================
  // Helpers
  // ===========================================================================

  private buildResult(agent: TrackedAgent): SubAgentResult {
    return {
      ok: agent.status === 'completed',
      result: agent.result,
      reports: agent.reports,
      error: agent.error,
      durationMs: Date.now() - agent.startTime,
    };
  }

  private notifyWaiters(agent: TrackedAgent): void {
    const result = this.buildResult(agent);
    for (const waiter of agent.completionWaiters) {
      waiter.resolve(result);
    }
    agent.completionWaiters = [];
  }

  // ===========================================================================
  // Cleanup
  // ===========================================================================

  /** Unsubscribe from all agent sessions. Called by the host on teardown. */
  async cleanup(): Promise<void> {
    for (const [, agent] of this._agents) {
      agent.unsubscribe?.();
      agent.unsubscribe = null;
    }
  }
}
