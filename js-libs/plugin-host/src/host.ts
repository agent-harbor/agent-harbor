// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The JavaScript Plugin Host.
 *
 * Responsibilities (X0 skeleton):
 * - Read the `experimental.plugins` gate; stay entirely inert when off.
 * - Discover plugin packages (a directory with an `ah-plugin.json`).
 * - Load each plugin in its **own worker** (thread) so its CPU/crash is contained.
 * - Supervise workers: a crash before the plugin finishes activating is retried
 *   with exponential backoff, up to a bound.
 * - Aggregate each plugin's panel registration + static frames.
 * - Build the `hello` handshake message that negotiates the protocol version and
 *   announces the loaded plugins to the core, preserving unknown manifest fields.
 */

import { readFileSync, readdirSync, existsSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Worker } from 'node:worker_threads';
import { PROTOCOL_MAJOR, type Message } from './protocol.js';
import type { FixedClock, HostToWorker, PanelContribution, WorkerToHost } from './plugin-api.js';
import { type Deployment, deploymentAdmitsPlugin } from './extension-points.js';
import { type PanelSpan, PanelSpans } from './panel-span.js';
import { type PluginOptionValues, defaultPluginOptions } from './plugin-options.js';

/** A discovered plugin package: its directory and parsed manifest. */
export interface DiscoveredPlugin {
  dir: string;
  manifest: PluginManifest;
}

/** The parsed `ah-plugin.json`, with unknown fields preserved. */
export interface PluginManifest {
  id: string;
  version: string;
  /** Entry module, relative to the plugin dir (default `index.mjs`). */
  main?: string;
  [key: string]: unknown;
}

/** A panel registered by a loaded plugin. */
export interface RegisteredPanel {
  pluginId: string;
  panel: PanelContribution;
  contributionId: string;
}

/** A web frame a plugin pushed. */
export interface WebFrame {
  contributionId: string;
  html: string;
  morph: 'outer' | 'inner';
  /** The contribution's placement hint, copied from its panel declaration. */
  span?: PanelSpan;
}

/** A TUI frame a plugin pushed. */
export interface TuiFrame {
  contributionId: string;
  ansi: string;
}

/** Everything a fully-loaded plugin produced. */
export interface LoadedPlugin {
  manifest: PluginManifest;
  panels: RegisteredPanel[];
  webFrames: WebFrame[];
  tuiFrames: TuiFrame[];
  restarts: number;
}

/** Options controlling a host instance. */
export interface HostOptions {
  /** The resolved config JSON (or the `experimental` subtree). */
  config?: unknown;
  /**
   * The deployment tier this host runs on. Defaults to `'oss'` so the default
   * product never loads a commercial-tier plugin; a commercial platform passes
   * `'commercial'`. Mirrors the WebUI `commercialAnalytics`/`promptFeed` gate.
   */
  deployment?: Deployment;
  /** Directory scanned for plugin packages. */
  pluginsDir: string;
  /** Deterministic clock/seed injected into every plugin. */
  clock?: FixedClock;
  /** Max worker restarts before giving up on a plugin (default 3). */
  maxRestarts?: number;
  /** Base backoff in ms (default 5). Doubles each attempt. */
  backoffBaseMs?: number;
  /** Injectable sleep so tests can run backoff without real delay. */
  sleep?: (ms: number) => Promise<void>;
  /**
   * Injectable worker factory. Defaults to a real `worker_threads` worker
   * running `worker.mjs`; tests may override to simulate crashes deterministically.
   */
  workerFactory?: WorkerFactory;
}

/** A live handle to a spawned worker: send events down, terminate it. */
export interface WorkerHandle {
  terminate: () => unknown;
  /** Send a message down to the worker (e.g. a forwarded `contribution/event`). */
  postMessage: (m: HostToWorker) => void;
}

/** Abstraction over spawning a plugin worker (real threads by default). */
export type WorkerFactory = (args: {
  pluginDir: string;
  main: string;
  pluginId: string;
  clock: FixedClock;
  /**
   * The plugin's resolved options (protocol 1.2), handed to the worker as
   * `ctx.options`. A host with no configuration passes the declared defaults.
   */
  options?: PluginOptionValues;
  onMessage: (m: WorkerToHost) => void;
  onExit: (code: number) => void;
  onError: (err: Error) => void;
}) => WorkerHandle;

const DEFAULT_CLOCK: FixedClock = {
  nowMs: Date.parse('2026-07-17T10:00:00Z'),
  nowIso: '2026-07-17T10:00:00Z',
  seed: 0,
};

const WORKER_URL = new URL('./worker.mjs', import.meta.url);

function defaultWorkerFactory(): WorkerFactory {
  return ({ pluginDir, main, pluginId, clock, options, onMessage, onExit, onError }) => {
    const worker = new Worker(fileURLToPath(WORKER_URL), {
      workerData: { pluginDir, main, pluginId, clock, options },
    });
    worker.on('message', (m: WorkerToHost) => onMessage(m));
    worker.on('error', (e: Error) => onError(e));
    worker.on('exit', (code: number) => onExit(code));
    return {
      terminate: () => worker.terminate(),
      postMessage: (m: HostToWorker) => worker.postMessage(m),
    };
  };
}

/** Read the `experimental.plugins` gate from a config object. */
export function pluginsEnabled(config: unknown): boolean {
  if (!config || typeof config !== 'object') return false;
  const c = config as Record<string, unknown>;
  // Accept either the full config ({experimental:{plugins}}) or the subtree.
  const exp = (c['experimental'] as Record<string, unknown> | undefined) ?? c;
  return exp?.['plugins'] === true;
}

export class PluginHost {
  private readonly opts: Required<
    Omit<HostOptions, 'config' | 'clock' | 'workerFactory' | 'deployment'>
  > &
    Pick<HostOptions, 'config' | 'clock' | 'workerFactory'> & { deployment: Deployment };
  private loaded: LoadedPlugin[] = [];

  constructor(options: HostOptions) {
    this.opts = {
      pluginsDir: options.pluginsDir,
      maxRestarts: options.maxRestarts ?? 3,
      backoffBaseMs: options.backoffBaseMs ?? 5,
      sleep: options.sleep ?? ((ms: number) => new Promise(r => setTimeout(r, ms))),
      config: options.config,
      deployment: options.deployment ?? 'oss',
      clock: options.clock ?? DEFAULT_CLOCK,
      workerFactory: options.workerFactory ?? defaultWorkerFactory(),
    };
  }

  /** The deployment tier this host runs on. */
  deployment(): Deployment {
    return this.opts.deployment;
  }

  /**
   * The discovered plugins this deployment admits: on OSS, commercial-tier
   * plugins are filtered out **structurally** so they are never loaded. This is
   * applied before any worker is spawned — the tier gate has teeth at the load
   * boundary, not merely at render.
   */
  admitted(): DiscoveredPlugin[] {
    return this.discover().filter(d => deploymentAdmitsPlugin(this.opts.deployment, d.manifest));
  }

  /** Whether the framework is enabled for this host's config. */
  enabled(): boolean {
    return pluginsEnabled(this.opts.config);
  }

  /** Discover plugin packages: subdirectories with an `ah-plugin.json`. */
  discover(): DiscoveredPlugin[] {
    if (!this.enabled()) return [];
    if (!existsSync(this.opts.pluginsDir)) return [];
    const out: DiscoveredPlugin[] = [];
    for (const entry of readdirSync(this.opts.pluginsDir)) {
      const dir = join(this.opts.pluginsDir, entry);
      if (!statSync(dir).isDirectory()) continue;
      const manifestPath = join(dir, 'ah-plugin.json');
      if (!existsSync(manifestPath)) continue;
      const manifest = JSON.parse(readFileSync(manifestPath, 'utf8')) as PluginManifest;
      out.push({ dir, manifest });
    }
    out.sort((a, b) => a.manifest.id.localeCompare(b.manifest.id));
    return out;
  }

  /**
   * Load all discovered plugins in their own workers, supervising each. When the
   * gate is off this loads nothing and returns an empty set — no worker is
   * spawned and no surface is exposed.
   */
  async load(): Promise<LoadedPlugin[]> {
    this.loaded = [];
    if (!this.enabled()) return this.loaded;

    // Only iterate the plugins this deployment admits: a commercial plugin on an
    // OSS deployment is never even considered, so no worker is spawned for it.
    for (const discovered of this.admitted()) {
      const loaded = await this.superviseOne(discovered);
      if (loaded) this.loaded.push(loaded);
    }
    return this.loaded;
  }

  /** The plugins successfully loaded so far. */
  loadedPlugins(): LoadedPlugin[] {
    return this.loaded;
  }

  /** Whether any plugin surface may be exposed for this host. */
  surfaceExposed(): boolean {
    return this.enabled() && this.loaded.length > 0;
  }

  /**
   * Build the `hello` handshake to relay to the core: the negotiated protocol
   * version plus every loaded plugin's manifest (unknown fields preserved).
   */
  helloMessage(): Message {
    return {
      method: 'hello',
      params: {
        protocol: `${PROTOCOL_MAJOR}`,
        plugins: this.loaded.map(p => this.manifestForHello(p.manifest)),
      },
    };
  }

  /** The `panels/register` messages for every registered panel. */
  panelRegistrations(): Message[] {
    const msgs: Message[] = [];
    for (const p of this.loaded) {
      for (const panel of p.panels) {
        msgs.push({
          method: 'panels/register',
          params: { pluginId: panel.pluginId, panel: panel.panel },
        });
      }
    }
    return msgs;
  }

  /** The `panel/web/frame` messages for every pushed web frame. */
  webFrameMessages(): Message[] {
    return this.loaded.flatMap(p =>
      p.webFrames.map(f => ({
        method: 'panel/web/frame',
        params: {
          contributionId: f.contributionId,
          viewer: 'fixed-viewer',
          html: f.html,
          morph: f.morph,
          ...(f.span ? { span: f.span } : {}),
        },
      })),
    );
  }

  /** The `panel/tui/frame` messages for every pushed TUI frame. */
  tuiFrameMessages(): Message[] {
    return this.loaded.flatMap(p =>
      p.tuiFrames.map(f => ({
        method: 'panel/tui/frame',
        params: {
          contributionId: f.contributionId,
          viewer: 'fixed-viewer',
          ansi: f.ansi,
        },
      })),
    );
  }

  /** Strip the host-only `main` field but preserve every other manifest field. */
  private manifestForHello(manifest: PluginManifest): Record<string, unknown> {
    const { main: _main, ...rest } = manifest;
    return rest;
  }

  /** Run one plugin, restarting its worker with backoff on early crash. */
  private async superviseOne(discovered: DiscoveredPlugin): Promise<LoadedPlugin | null> {
    const main = discovered.manifest.main ?? 'index.mjs';
    let attempt = 0;
    for (;;) {
      try {
        const artifacts = await this.runOnce(discovered, main);
        return { manifest: discovered.manifest, ...artifacts, restarts: attempt };
      } catch {
        if (attempt >= this.opts.maxRestarts) {
          // Give up on this plugin; a broken plugin never destabilizes the host.
          return null;
        }
        const delay = this.opts.backoffBaseMs * 2 ** attempt;
        attempt += 1;
        await this.opts.sleep(delay);
      }
    }
  }

  /** Spawn one worker and collect its artifacts until it reports `ready`. */
  private runOnce(
    discovered: DiscoveredPlugin,
    main: string,
  ): Promise<Omit<LoadedPlugin, 'manifest' | 'restarts'>> {
    return new Promise((resolve, reject) => {
      const panels: RegisteredPanel[] = [];
      const webFrames: WebFrame[] = [];
      const tuiFrames: TuiFrame[] = [];
      const spans = new PanelSpans(discovered.manifest.id, discovered.manifest);
      let settled = false;

      const finish = (fn: () => void) => {
        if (settled) return;
        settled = true;
        void handle.terminate();
        fn();
      };

      const handle = this.opts.workerFactory!({
        pluginDir: discovered.dir,
        main,
        pluginId: discovered.manifest.id,
        clock: this.opts.clock!,
        // The batch host has no configuration: every plugin gets its defaults.
        options: defaultPluginOptions(discovered.manifest.id, discovered.manifest),
        onMessage: m => {
          switch (m.type) {
            case 'registerPanel':
              spans.register(m.panel);
              panels.push({
                pluginId: m.pluginId,
                panel: m.panel,
                contributionId: `${m.pluginId}:${m.panel.id}`,
              });
              break;
            case 'webFrame': {
              const span = spans.spanOf(m.contributionId);
              webFrames.push({
                contributionId: m.contributionId,
                html: m.html,
                morph: m.morph,
                ...(span ? { span } : {}),
              });
              break;
            }
            case 'tuiFrame':
              tuiFrames.push({ contributionId: m.contributionId, ansi: m.ansi });
              break;
            case 'timeseriesAppend':
            case 'timeseriesQuery':
            case 'storageDir':
              // PF-AREQ6 / PF-AREQ7: the batch host keeps no state, so it
              // answers at once rather than leaving the plugin waiting.
              handle.postMessage({
                type: 'storeResult',
                reqId: m.reqId,
                ok: false,
                code: 'unavailable',
                error: 'the batch plugin host keeps no state directory',
              });
              break;
            case 'error':
              finish(() => reject(new Error(m.message)));
              break;
            case 'ready':
              finish(() => resolve({ panels, webFrames, tuiFrames }));
              break;
          }
        },
        onError: err => finish(() => reject(err)),
        onExit: code => {
          if (code !== 0) finish(() => reject(new Error(`worker exited with code ${code}`)));
        },
      });
    });
  }
}
