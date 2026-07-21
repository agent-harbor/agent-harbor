/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * LivePluginPanels — the WebUI mini-LiveView panel container (Plugin-Framework
 * X7a).
 *
 * The Analytics screen becomes a **container** that lays plugin `panel`
 * contributions out in a CSS grid, owns the scope tab strip (session / project /
 * global) + time range, and forwards `scope` / `timeRange` changes to the
 * plugins. It mounts the host's framework-agnostic
 * {@link ClientRuntime | mini-LiveView client runtime}, subscribes to the
 * multiplexed `panel/web/frame` SSE stream, demuxes each frame by contribution
 * id, and **morphs** it into the right box — preserving focus / form / scroll.
 *
 * Trust boundary: **plugin code never runs in the browser.** The runtime only
 * ever receives host-mediated, sanitized HTML frames; declarative bindings
 * (`data-ah-action`, `data-ah-model`) are delegated and forwarded back to the
 * host as `contribution/event`s, which drive the next frame.
 *
 * The whole thing only mounts behind `experimental.plugins`; the caller gates on
 * the capability so that with the flag off nothing here loads, connects, or
 * renders.
 */

import { createSignal, onCleanup, onMount, For } from 'solid-js';
import {
  createRuntime,
  type ClientRuntime,
  type RuntimeEvent,
  type WebFramePayload,
} from '@agent-harbor/plugin-host/client-runtime';

/** The SSE event name plugin web frames are carried under (kept in lock-step
 * with `ah_plugin_protocol::relay::WEB_FRAME_EVENT` on the Rust relay). */
const WEB_FRAME_EVENT = 'plugin.panel.web.frame';

/** A scope tier the container can switch between. */
export interface PluginScopeOption {
  tier: 'session' | 'project' | 'global';
  label: string;
}

export interface LivePluginPanelsProps {
  /** SSE endpoint the runtime subscribes to for `panel/web/frame` events. */
  framesUrl: string;
  /** Endpoint the runtime POSTs `contribution/event`s to (the round-trip). */
  eventsUrl: string;
  /** The scope tabs to offer; the first is selected initially. */
  scopes: PluginScopeOption[];
  /** The time ranges to offer; the first is selected initially. */
  timeRanges?: string[];
}

const DEFAULT_TIME_RANGES = ['24h', '7d', '30d'];

export default function LivePluginPanels(props: LivePluginPanelsProps) {
  const scopes = () =>
    props.scopes.length > 0 ? props.scopes : [{ tier: 'global', label: 'Global' } as const];
  const timeRanges = () => props.timeRanges ?? DEFAULT_TIME_RANGES;

  const [scope, setScope] = createSignal<PluginScopeOption['tier']>(scopes()[0]!.tier);
  const [timeRange, setTimeRange] = createSignal<string>(timeRanges()[0]!);
  const [connected, setConnected] = createSignal(false);

  let container!: HTMLDivElement;
  let runtime: ClientRuntime | undefined;
  let source: EventSource | undefined;

  /** Forward a `contribution/event` back to the host over the wire. */
  const send = (event: RuntimeEvent): void => {
    void fetch(props.eventsUrl, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(event),
      // The host may live on a different origin (e.g. an e2e harness); we never
      // send credentials with plugin events.
      credentials: 'omit',
    }).catch(() => {
      /* a transient event-post failure must never crash the WebUI */
    });
  };

  /** Broadcast a container-owned scope / timeRange change to every panel box so
   * the plugin can re-scope. Modeled as an `input` event per contribution. */
  const forwardScope = (): void => {
    if (!runtime) return;
    for (const box of Array.from(
      container.querySelectorAll<HTMLElement>('[data-ah-contribution]'),
    )) {
      const contributionId = box.getAttribute('data-ah-contribution');
      if (!contributionId) continue;
      send({
        contributionId,
        surface: 'web',
        type: 'input',
        name: 'scope',
        value: { scope: scope(), timeRange: timeRange() },
      });
    }
  };

  const selectScope = (tier: PluginScopeOption['tier']): void => {
    setScope(tier);
    forwardScope();
  };
  const selectTimeRange = (range: string): void => {
    setTimeRange(range);
    forwardScope();
  };

  onMount(() => {
    // Client-only: the runtime binds to the live DOM. Never runs during SSR.
    if (typeof window === 'undefined' || typeof EventSource === 'undefined') return;

    runtime = createRuntime({ document, root: container, send });

    source = new EventSource(props.framesUrl, { withCredentials: false });
    source.addEventListener('open', () => setConnected(true));
    source.addEventListener(WEB_FRAME_EVENT, (ev: MessageEvent) => {
      try {
        const payload = JSON.parse(ev.data) as WebFramePayload;
        runtime?.applyWebFrame(payload);
      } catch {
        /* a malformed frame is dropped; the box keeps its last good state */
      }
    });
  });

  onCleanup(() => {
    source?.close();
    source = undefined;
    runtime = undefined;
  });

  return (
    <section
      class="flex flex-col gap-3 px-6 pb-6"
      data-testid="plugin-panels"
      data-plugin-connected={connected() ? 'true' : 'false'}
    >
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex gap-1" role="tablist" aria-label="Plugin panel scope">
          <For each={scopes()}>
            {s => (
              <button
                type="button"
                role="tab"
                class="rounded px-3 py-1 text-sm"
                classList={{
                  'bg-surface-hover text-heading': scope() === s.tier,
                  'text-secondary hover:bg-surface-hover/50': scope() !== s.tier,
                }}
                aria-selected={scope() === s.tier}
                data-testid={`plugin-scope-${s.tier}`}
                onClick={() => selectScope(s.tier)}
              >
                {s.label}
              </button>
            )}
          </For>
        </div>
        <div class="flex gap-1" role="group" aria-label="Plugin panel time range">
          <For each={timeRanges()}>
            {r => (
              <button
                type="button"
                class="rounded px-2 py-1 text-xs"
                classList={{
                  'bg-surface-hover text-heading': timeRange() === r,
                  'text-secondary hover:bg-surface-hover/50': timeRange() !== r,
                }}
                aria-pressed={timeRange() === r}
                data-testid={`plugin-time-range-${r}`}
                onClick={() => selectTimeRange(r)}
              >
                {r}
              </button>
            )}
          </For>
        </div>
      </div>

      {/* The panel-container CSS grid: each plugin `panel` contribution is
          morphed into its own box (created lazily by the runtime, keyed by
          `data-ah-contribution`). */}
      <div
        ref={container}
        class="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3"
        data-testid="plugin-panel-container"
      />
    </section>
  );
}
