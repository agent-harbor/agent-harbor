// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The API surface a plugin sees inside its worker, plus the internal messages a
 * worker exchanges with the {@link PluginHost}. This is deliberately tiny for
 * X0: register one panel and push one static frame per surface.
 */

/** A deterministic clock/seed injected by the host so frames are byte-exact. */
export interface FixedClock {
  /** Milliseconds since the Unix epoch, frozen for the run. */
  nowMs: number;
  /** ISO-8601 rendering of {@link nowMs}. */
  nowIso: string;
  /** A fixed seed for any pseudo-randomness a plugin needs. */
  seed: number;
}

/** A `panel` contribution declaration. */
export interface PanelContribution {
  id: string;
  title?: string;
  minSize?: { w: number; h: number };
  [key: string]: unknown;
}

/** The context handed to a plugin's `activate` function. */
export interface PluginContext {
  readonly pluginId: string;
  readonly clock: FixedClock;
  /** Register one panel contribution. Returns its fully-qualified id. */
  registerPanel(panel: PanelContribution): string;
  /** Push a static/streamed HTML frame to a contribution's WebUI box. */
  pushWebFrame(contributionId: string, html: string, morph?: 'outer' | 'inner'): void;
  /** Push a static/streamed ANSI terminal frame to a contribution's TUI box. */
  pushTuiFrame(contributionId: string, ansi: string): void;
}

/** A plugin module exports `activate(ctx)`. */
export interface PluginModule {
  activate(ctx: PluginContext): void | Promise<void>;
}

/** Messages a worker sends up to the host. */
export type WorkerToHost =
  | { type: 'registerPanel'; pluginId: string; panel: PanelContribution }
  | { type: 'webFrame'; contributionId: string; html: string; morph: 'outer' | 'inner' }
  | { type: 'tuiFrame'; contributionId: string; ansi: string }
  | { type: 'ready' }
  | { type: 'error'; message: string };

/** Messages the host sends down to a worker. */
export type HostToWorker = { type: 'activate'; pluginId: string; clock: FixedClock };
