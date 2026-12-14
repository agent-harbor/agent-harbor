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
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { TENANT_HEADER, tenantEventSourceInit, withTenantParam } from './tenant';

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
  /** The authenticated viewer's tenant (the `tenantId` from `/api/v1/user/me`).
   * When set, it is sent so the
   * server binds this stream to the viewer's tenant; when absent the default
   * single-tenant path is used unchanged. */
  tenant?: string | undefined;
  /** Where the frames come from and the events go; absent: the live SSE stream
   * and event endpoint above. A story or a test supplies a stand-in. */
  transport?: PluginPanelTransport;
}

/** The two directions of the panel container's link to the plugin host. */
export interface PluginPanelTransport {
  /** Starts delivering frames; returns the disconnect. */
  connect: (handlers: {
    onOpen: () => void;
    onFrame: (frame: WebFramePayload) => void;
  }) => () => void;
  /** Forwards a `contribution/event` to the host. */
  send: (event: RuntimeEvent) => void;
}

/** The live transport: the `panel/web/frame` SSE stream and the event endpoint. */
export function createLivePluginPanelTransport(props: {
  framesUrl: string;
  eventsUrl: string;
  tenant?: string | undefined;
}): PluginPanelTransport {
  return {
    send: event => {
      const headers: Record<string, string> = { 'Content-Type': 'application/json' };
      if (props.tenant) headers[TENANT_HEADER] = props.tenant;
      void fetch(props.eventsUrl, {
        method: 'POST',
        headers,
        body: JSON.stringify(event),
        // Include the same-origin session cookie only when a tenant is known, so
        // the server can authorize it; otherwise never send credentials (the host
        // may live on a different origin, e.g. an e2e harness).
        credentials: props.tenant ? 'include' : 'omit',
      }).catch(() => {
        /* a transient event-post failure must never crash the WebUI */
      });
    },
    connect: handlers => {
      // Client-only: never runs during SSR.
      if (typeof window === 'undefined' || typeof EventSource === 'undefined') return () => {};
      const source = new EventSource(
        withTenantParam(props.framesUrl, props.tenant),
        tenantEventSourceInit(props.tenant),
      );
      source.addEventListener('open', () => handlers.onOpen());
      source.addEventListener(WEB_FRAME_EVENT, (ev: MessageEvent) => {
        try {
          handlers.onFrame(JSON.parse(ev.data) as WebFramePayload);
        } catch {
          /* a malformed frame is dropped; the box keeps its last good state */
        }
      });
      return () => source.close();
    },
  };
}

const DEFAULT_TIME_RANGES = ['24h', '7d', '30d'];

/**
 * The panel-container CSS grid: each plugin `panel` contribution is morphed
 * into its own box (created lazily by the runtime, keyed by
 * `data-ah-contribution`). Exported so StoryBook prototypes of a plugin panel
 * mount its frames in the same box the Analytics screen gives it.
 */
export function PluginPanelGrid(props: { ref: (el: HTMLDivElement) => void }) {
  return (
    <div
      ref={props.ref}
      class="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3"
      data-testid="plugin-panel-container"
    />
  );
}

export default function LivePluginPanels(props: LivePluginPanelsProps) {
  const scopes = () =>
    props.scopes.length > 0
      ? props.scopes
      : [
          {
            tier: 'global',
            label: format(
              t({ comment: "The plugin panels' scope: every session and project." })`Global`,
            ),
          } as const,
        ];
  const timeRanges = () => props.timeRanges ?? DEFAULT_TIME_RANGES;

  const [scope, setScope] = createSignal<PluginScopeOption['tier']>(scopes()[0]!.tier);
  const [timeRange, setTimeRange] = createSignal<string>(timeRanges()[0]!);
  const [connected, setConnected] = createSignal(false);

  let container!: HTMLDivElement;
  let runtime: ClientRuntime | undefined;

  const transport = props.transport ?? createLivePluginPanelTransport(props);
  /** Forward a `contribution/event` back to the host. */
  const send = (event: RuntimeEvent): void => transport.send(event);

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

  let disconnect: (() => void) | undefined;

  onMount(() => {
    // Client-only: the runtime binds to the live DOM. Never runs during SSR.
    if (typeof window === 'undefined') return;
    runtime = createRuntime({ document, root: container, send });
    disconnect = transport.connect({
      onOpen: () => setConnected(true),
      onFrame: frame => runtime?.applyWebFrame(frame),
    });
  });

  onCleanup(() => {
    disconnect?.();
    disconnect = undefined;
    runtime = undefined;
  });

  return (
    <section
      class="flex flex-col gap-3 px-6 pb-6"
      data-testid="plugin-panels"
      data-plugin-connected={connected() ? 'true' : 'false'}
    >
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex gap-1" role="tablist" aria-label={format(t`Plugin panel scope`)}>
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
        <div class="flex gap-1" role="group" aria-label={format(t`Plugin panel time range`)}>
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

      <PluginPanelGrid
        ref={el => {
          container = el;
        }}
      />
    </section>
  );
}
