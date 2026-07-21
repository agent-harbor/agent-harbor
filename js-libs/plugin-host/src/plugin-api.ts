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

/**
 * A typed interaction the container forwards to a contribution. Mirrors the
 * `contribution/event` protocol message: `type` is one of `action`, `input`,
 * `key`, `scope`, `timeRange`, `theme`.
 */
export interface ContributionEvent {
  contributionId: string;
  surface: 'web' | 'tui';
  type: string;
  name?: string;
  value?: unknown;
}

/** A handler a plugin registers to react to `contribution/event`s. */
export type ContributionEventHandler = (event: ContributionEvent) => void | Promise<void>;

// The canonical `RepoRef` / `ProviderRef` live in `services.ts`; re-use them so a
// consumer sees one shape across the batch and live paths (imported, not
// re-exported, to keep a single export site).
import type { ProviderRef, RepoRef } from './services.js';

/**
 * A provider's `service/invoke` handler (X4/X5). Runs **in the provider's own
 * worker** with the provider's secrets; answers a brokered call with normalized
 * data. May be async.
 */
export type ServiceInvokeHandler = (method: string, args: unknown) => unknown | Promise<unknown>;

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
  /**
   * Push a tiny typed frame to a host-managed inline **slot** location (the
   * status bar, a task-card badge, an indicator). The host owns placement and a
   * hard size cap per location; the plugin supplies a small web/TUI frame.
   */
  pushSlotFrame(contributionId: string, slot: SlotFrame): void;
  /**
   * React to interactions the container forwards (action/input/key/scope/
   * timeRange/theme). The handler runs **in the worker** — never in the browser
   * — and typically updates state and pushes a new frame (the LiveView loop).
   */
  onEvent(handler: ContributionEventHandler): void;

  // --- X5: services & composition over live worker_threads ---

  /**
   * (Provider) Register the handler for brokered `service/invoke` calls. The host
   * routes a consumer's call to this handler, which runs in THIS worker with this
   * plugin's own secrets, and returns normalized data.
   */
  onServiceInvoke(handler: ServiceInvokeHandler): void;
  /**
   * (Provider) Read one of this plugin's own granted secrets (injected by the
   * host into this worker only). The consumer never receives these.
   */
  secret(name: string): string | undefined;
  /**
   * (Consumer) The registry handle over the wire: enumerate the providers of an
   * interface, optionally filtered to those supporting `repo`
   * (`forges.detect(repo)`). Round-trips to the host broker.
   */
  listProviders(iface: string, repo?: RepoRef): Promise<ProviderRef[]>;
  /**
   * (Consumer) Invoke a provider method through the host broker over a real
   * `service/invoke` → `service/result` round-trip. Never peer-to-peer.
   */
  invokeService(iface: string, provider: string, method: string, args: unknown): Promise<unknown>;
  /** (Consumer) Upsert an actionable inbox item (attributed to this plugin). */
  upsertInbox(contributionId: string, item: unknown): void;
  /** (Consumer) Retract a previously-upserted inbox item by id. */
  retractInbox(contributionId: string, itemId: string): void;
  /**
   * (Commercial) Contribute one informational per-user activity item. The host
   * owns ordering/sanitization and NEVER invokes this on an OSS deployment.
   */
  pushActivity(contributionId: string, item: unknown): void;
}

/** A tiny typed frame for a host-managed inline slot location. */
export interface SlotFrame {
  /** `status-bar` | `task-card-badge` | `indicator`. */
  location: string;
  /** The web (HTML) content, if the plugin targets web. */
  web?: string;
  /** The TUI (ANSI) content, if the plugin targets the TUI. */
  tui?: string;
  /** The requested content size (the host clamps to the location max). */
  box: { w: number; h: number };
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
  | {
      type: 'slotFrame';
      contributionId: string;
      location: string;
      web?: string;
      tui?: string;
      box: { w: number; h: number };
    }
  | { type: 'ready' }
  | { type: 'error'; message: string }
  // X5 — services & composition:
  | { type: 'inboxUpsert'; contributionId: string; item: unknown }
  | { type: 'inboxRetract'; contributionId: string; itemId: string }
  // X7b — commercial activity feed:
  | { type: 'activityItem'; contributionId: string; item: unknown }
  // (consumer) ask the host broker to enumerate/detect providers:
  | { type: 'listProviders'; queryId: string; interface: string; repo?: RepoRef }
  // (consumer) invoke a provider method through the broker:
  | {
      type: 'serviceCall';
      callId: string;
      interface: string;
      provider: string;
      method: string;
      args: unknown;
    }
  // (provider) answer a brokered service/invoke:
  | { type: 'serviceResult'; requestId: string; value?: unknown; error?: string };

/** Messages the host sends down to a worker. */
export type HostToWorker =
  | { type: 'activate'; pluginId: string; clock: FixedClock }
  | { type: 'event'; event: ContributionEvent }
  // X5:
  | { type: 'providersList'; queryId: string; providers: ProviderRef[] }
  | { type: 'serviceResponse'; callId: string; ok: boolean; value?: unknown; error?: string }
  // (provider) a brokered service/invoke to answer:
  | { type: 'serviceInvoke'; requestId: string; interface: string; method: string; args: unknown };
