// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The **live** side of the Plugin Host: a per-plugin session that keeps its
 * worker alive, streams frames out, forwards `contribution/event`s in, and
 * enforces resource budgets.
 *
 * Per the Plugin Framework trust model, per-frame **size** and per-contribution
 * **frame-rate** budgets prevent a plugin from wedging the render loop or
 * flooding the transport. A breach is treated exactly like a crash: the worker is
 * killed and **restarted with backoff** (reusing X0's supervision), so one
 * misbehaving plugin never destabilizes the host or perturbs another plugin's
 * session. The whole thing stays inert unless `experimental.plugins` is on.
 */

import { fileURLToPath } from 'node:url';
import { Worker } from 'node:worker_threads';
import type { DiscoveredPlugin, WorkerFactory, WorkerHandle } from './host.js';
import type { ContributionEvent, FixedClock, WorkerToHost } from './plugin-api.js';
import { type PanelSpan, PanelSpans } from './panel-span.js';
import { defaultPluginOptions } from './plugin-options.js';

/** Per-frame size and per-contribution frame-rate budgets. */
export interface FrameBudget {
  /** Max bytes for a single frame (HTML or ANSI). */
  maxFrameBytes: number;
  /** Max frames a contribution may push within {@link windowMs}. */
  maxFramesPerWindow: number;
  /** The sliding rate window, in ms. */
  windowMs: number;
}

/** A sensible default budget (generous; a real plugin never hits it). */
export const DEFAULT_BUDGET: FrameBudget = {
  maxFrameBytes: 256 * 1024,
  maxFramesPerWindow: 60,
  windowMs: 1000,
};

/** The outcome of a budget check. */
export type BudgetCheck = { breach: false } | { breach: true; reason: 'frame-size' | 'frame-rate' };

/** Tracks a contribution's frame budget over a sliding window. */
export class BudgetTracker {
  private readonly stamps: number[] = [];

  constructor(
    private readonly budget: FrameBudget,
    private readonly now: () => number,
  ) {}

  /** Check a frame of `bytes`, recording it against the rate window. */
  check(bytes: number): BudgetCheck {
    if (bytes > this.budget.maxFrameBytes) {
      return { breach: true, reason: 'frame-size' };
    }
    const t = this.now();
    // Drop stamps outside the window.
    while (this.stamps.length > 0 && t - this.stamps[0]! >= this.budget.windowMs) {
      this.stamps.shift();
    }
    this.stamps.push(t);
    if (this.stamps.length > this.budget.maxFramesPerWindow) {
      return { breach: true, reason: 'frame-rate' };
    }
    return { breach: false };
  }
}

/** A frame delivered to the container (already budget-checked). */
export interface DeliveredFrame {
  contributionId: string;
  surface: 'web' | 'tui';
  html?: string;
  ansi?: string;
  morph?: 'outer' | 'inner';
  /** A web frame's placement hint, copied from its panel declaration. */
  span?: PanelSpan;
  bytes: number;
}

/** A recorded budget breach. */
export interface BreachInfo {
  pluginId: string;
  contributionId: string;
  reason: 'frame-size' | 'frame-rate';
  restarts: number;
}

export interface LiveSessionOptions {
  discovered: DiscoveredPlugin;
  clock: FixedClock;
  workerFactory: WorkerFactory;
  budget: FrameBudget;
  /** Clock for rate tracking (injectable for determinism). */
  now?: () => number;
  maxRestarts?: number;
  backoffBaseMs?: number;
  sleep?: (ms: number) => Promise<void>;
  /** Called for every budget-conformant frame the plugin pushes. */
  onFrame?: (frame: DeliveredFrame) => void;
  /** Called when a budget breach kills the worker. */
  onBreach?: (info: BreachInfo) => void;
}

/** The default (real) worker factory, mirroring the batch host's. */
const WORKER_URL = new URL('./worker.mjs', import.meta.url);
export function defaultLiveWorkerFactory(): WorkerFactory {
  return ({ pluginDir, main, pluginId, clock, options, onMessage, onExit, onError }) => {
    const worker = new Worker(fileURLToPath(WORKER_URL), {
      workerData: { pluginDir, main, pluginId, clock, options },
    });
    worker.on('message', (m: WorkerToHost) => onMessage(m));
    worker.on('error', (e: Error) => onError(e));
    worker.on('exit', (code: number) => onExit(code));
    return {
      terminate: () => worker.terminate(),
      postMessage: m => worker.postMessage(m),
    };
  };
}

/** A budget breach surfaced as a control-flow signal inside the supervise loop. */
class BudgetBreach extends Error {
  constructor(public readonly reason: 'frame-size' | 'frame-rate') {
    super(`budget breach: ${reason}`);
  }
}

/** A live, supervised session for a single plugin. */
export class LiveSession {
  private readonly discovered: DiscoveredPlugin;
  private readonly clock: FixedClock;
  private readonly workerFactory: WorkerFactory;
  private readonly budget: FrameBudget;
  private readonly now: () => number;
  private readonly maxRestarts: number;
  private readonly backoffBaseMs: number;
  private readonly sleep: (ms: number) => Promise<void>;
  private readonly onFrame: ((frame: DeliveredFrame) => void) | undefined;
  private readonly onBreach: ((info: BreachInfo) => void) | undefined;
  private handle: WorkerHandle | undefined;
  private tracker: BudgetTracker;
  private _restarts = 0;
  private _gaveUp = false;
  private _alive = false;

  constructor(options: LiveSessionOptions) {
    this.discovered = options.discovered;
    this.clock = options.clock;
    this.workerFactory = options.workerFactory;
    this.budget = options.budget;
    this.now = options.now ?? (() => Date.now());
    this.maxRestarts = options.maxRestarts ?? 3;
    this.backoffBaseMs = options.backoffBaseMs ?? 5;
    this.sleep = options.sleep ?? ((ms: number) => new Promise(r => setTimeout(r, ms)));
    this.onFrame = options.onFrame;
    this.onBreach = options.onBreach;
    this.tracker = new BudgetTracker(this.budget, this.now);
  }

  /** How many times the worker was restarted (breach or crash) before it stuck. */
  get restarts(): number {
    return this._restarts;
  }

  /** Whether supervision exhausted its restart budget and gave up. */
  get gaveUp(): boolean {
    return this._gaveUp;
  }

  /** Whether the session is currently live (activated, worker running). */
  get alive(): boolean {
    return this._alive;
  }

  /**
   * Start (and supervise) the session. Resolves once the plugin activates; a
   * crash or budget breach during activation restarts the worker with backoff up
   * to the bound, after which the session is marked as given up.
   */
  async start(): Promise<void> {
    let attempt = 0;
    for (;;) {
      // Fresh tracker per attempt so a restarted worker starts clean.
      this.tracker = new BudgetTracker(this.budget, this.now);
      try {
        await this.runOnce();
        this._restarts = attempt;
        this._alive = true;
        return;
      } catch {
        if (attempt >= this.maxRestarts) {
          this._restarts = attempt;
          this._gaveUp = true;
          return;
        }
        const delay = this.backoffBaseMs * 2 ** attempt;
        attempt += 1;
        await this.sleep(delay);
      }
    }
  }

  /** Forward a `contribution/event` down to the (live) worker. */
  sendEvent(event: ContributionEvent): void {
    if (!this._alive || !this.handle) {
      throw new Error('session is not live; cannot forward events');
    }
    this.handle.postMessage({ type: 'event', event });
  }

  /** Terminate the worker and end the session. */
  stop(): void {
    this._alive = false;
    void this.handle?.terminate();
    this.handle = undefined;
  }

  /** Spawn one worker; resolve on `ready`, reject on crash/breach. */
  private runOnce(): Promise<void> {
    const discovered = this.discovered;
    const main = (discovered.manifest.main as string | undefined) ?? 'index.mjs';
    return new Promise<void>((resolve, reject) => {
      const spans = new PanelSpans(discovered.manifest.id, discovered.manifest);
      let settled = false;

      const fail = (err: Error) => {
        if (settled) return;
        settled = true;
        this._alive = false;
        void handle.terminate();
        this.handle = undefined;
        reject(err);
      };

      const deliver = (frame: DeliveredFrame) => {
        const check = this.tracker.check(frame.bytes);
        if (check.breach) {
          this.onBreach?.({
            pluginId: discovered.manifest.id,
            contributionId: frame.contributionId,
            reason: check.reason,
            restarts: this._restarts,
          });
          // The breaching frame is NEVER delivered. Pre-activation: fail so the
          // supervise loop restarts with backoff. Post-activation: kill the live
          // worker and restart it in the background.
          if (!settled) {
            fail(new BudgetBreach(check.reason));
          } else {
            settled = true;
            this._alive = false;
            void handle.terminate();
            this.handle = undefined;
            void this.start().catch(() => {});
          }
          return;
        }
        this.onFrame?.(frame);
      };

      const handle = this.workerFactory({
        pluginDir: discovered.dir,
        main,
        pluginId: discovered.manifest.id,
        clock: this.clock,
        // A live session has no configuration: the plugin gets its defaults.
        options: defaultPluginOptions(discovered.manifest.id, discovered.manifest),
        onMessage: (m: WorkerToHost) => {
          switch (m.type) {
            case 'registerPanel':
              spans.register(m.panel);
              break;
            case 'webFrame': {
              const span = spans.spanOf(m.contributionId);
              deliver({
                contributionId: m.contributionId,
                surface: 'web',
                html: m.html,
                morph: m.morph,
                ...(span ? { span } : {}),
                bytes: Buffer.byteLength(m.html, 'utf8'),
              });
              break;
            }
            case 'tuiFrame':
              deliver({
                contributionId: m.contributionId,
                surface: 'tui',
                ansi: m.ansi,
                bytes: Buffer.byteLength(m.ansi, 'utf8'),
              });
              break;
            case 'timeseriesAppend':
            case 'timeseriesQuery':
            case 'storageDir':
              // PF-AREQ6 / PF-AREQ7: a live session keeps no state, so it
              // answers at once rather than leaving the plugin waiting.
              handle.postMessage({
                type: 'storeResult',
                reqId: m.reqId,
                ok: false,
                code: 'unavailable',
                error: 'this live session keeps no state directory',
              });
              break;
            case 'error':
              fail(new Error(m.message));
              break;
            case 'ready':
              if (!settled) {
                settled = true;
                this.handle = handle;
                this._alive = true;
                resolve();
              }
              break;
          }
        },
        onError: err => fail(err),
        onExit: code => {
          if (code !== 0) fail(new Error(`worker exited with code ${code}`));
        },
      });
      this.handle = handle;
    });
  }
}
