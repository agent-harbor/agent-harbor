/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Authenticated SSR-safe Agent Harbor WebUI route `/replay/canvas`
 * (`ICSR-AREQ9`, `ICSR-AREQ10`).
 *
 * Dynamically imports `@agent-harbor/canvas-replay` inside `onMount` on the
 * client (matching `TerminalPanel.tsx`), consumes daemon-served replay bundles
 * via `/api/v1/replay/canvas/{bundle_id}/manifest` and `/chunks/{*path}`,
 * supports on-demand campaign/session indexing via
 * `POST /api/v1/replay/canvas/build`, and links the Provenance Inspector
 * directly to `/tasks/{session_id}`.
 */

import { Meta, Title } from '@solidjs/meta';
import { A, useSearchParams, type RouteDefinition } from '@solidjs/router';
import { Show, createSignal, onCleanup, onMount, type JSX } from 'solid-js';
import { isServer } from 'solid-js/web';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import type {
  CanvasReplayControllerApi,
  CanvasReplayHandle,
  LayoutMode,
  SessionEntry,
} from '@agent-harbor/canvas-replay';

export const route = {
  load: async () => {
    // Client-mounted WebGL2/Canvas2D engine; no server preload required.
  },
} satisfies RouteDefinition;

interface CanvasBuildStatusResponse {
  bundle_id: string;
  status: 'building' | 'ready' | 'failed';
  manifest_url: string;
  chunks_base_url: string;
  status_url: string;
  ahrc_url?: string;
  error?: string;
}

const VALID_LAYOUTS = new Set<string>([
  'milestone_cluster',
  'host_grid',
  'hierarchy_tree',
  'timeline_spiral',
]);

function firstParam(value: string | string[] | undefined): string | undefined {
  const raw = Array.isArray(value) ? value[0] : value;
  const trimmed = raw?.trim();
  return trimmed && trimmed.length > 0 ? trimmed : undefined;
}

function parseLayout(raw: string | undefined): LayoutMode | undefined {
  return raw && VALID_LAYOUTS.has(raw) ? (raw as LayoutMode) : undefined;
}

function resolveTaskDetailsUrl(session: SessionEntry): string {
  return `/tasks/${encodeURIComponent(session.session_id)}`;
}

async function pollBuildUntilReady(
  statusUrl: string,
  fetchImpl: typeof fetch,
  isCancelled: () => boolean,
): Promise<CanvasBuildStatusResponse> {
  const maxAttempts = 120;
  for (let attempt = 0; attempt < maxAttempts; attempt++) {
    if (isCancelled()) {
      throw new Error('Cancelled');
    }
    const res = await fetchImpl(statusUrl, {
      method: 'GET',
      credentials: 'include',
    });
    if (!res.ok) {
      throw new Error(`HTTP ${res.status} polling canvas replay build status`);
    }
    const body = (await res.json()) as CanvasBuildStatusResponse;
    if (body.status === 'ready') {
      return body;
    }
    if (body.status === 'failed') {
      throw new Error(body.error ?? 'Canvas replay bundle build failed');
    }
    await new Promise(resolve => setTimeout(resolve, 250));
  }
  throw new Error('Timed out waiting for canvas replay bundle build');
}

export interface ReplayCanvasPageProps {
  /** Optional hook for tests/callers to observe the live player controller API. */
  onPlayerReady?: (api: CanvasReplayControllerApi) => void;
}

export default function ReplayCanvasRoute(props: ReplayCanvasPageProps = {}): JSX.Element {
  const [searchParams] = useSearchParams();
  let mountContainer: HTMLDivElement | undefined;
  let activeHandle: CanvasReplayHandle | null = null;
  let cancelled = false;

  const [statusMessage, setStatusMessage] = createSignal<string>(
    format(t`Preparing infinite-canvas session replay…`),
  );
  const [phase, setPhase] = createSignal<'idle' | 'building' | 'mounted' | 'error'>('idle');
  const [errorDetail, setErrorDetail] = createSignal<string | null>(null);
  const [bundleTitle, setBundleTitle] = createSignal<string | null>(null);

  const authFetch = (input: string, init?: RequestInit): Promise<Response> =>
    fetch(input, { ...init, credentials: 'include' });

  const mountTarget = async (target: {
    manifestUrl?: string;
    ahrcUrl?: string;
    choreographyUrl?: string;
    layout?: LayoutMode;
  }): Promise<void> => {
    if (isServer || cancelled || !mountContainer) return;

    activeHandle?.dispose();
    activeHandle = null;

    setErrorDetail(null);
    setStatusMessage(format(t`Loading canvas replay engine…`));

    const mod = await import('@agent-harbor/canvas-replay');
    if (cancelled || !mountContainer) return;

    const handle = mod.mountCanvasReplay(mountContainer, {
      ...(target.manifestUrl ? { manifestUrl: target.manifestUrl } : {}),
      ...(target.ahrcUrl ? { ahrcUrl: target.ahrcUrl } : {}),
      ...(target.choreographyUrl ? { choreographyUrl: target.choreographyUrl } : {}),
      ...(target.layout ? { initialLayout: target.layout } : {}),
      fetchImpl: authFetch,
      resolveTaskDetailsUrl,
      syncHash: true,
      allowDownloadAhr: true,
      onReady: api => {
        if (cancelled) return;
        const loadedManifest = api.getManifest();
        if (loadedManifest?.title) {
          setBundleTitle(loadedManifest.title);
        }
        setPhase('mounted');
        props.onPlayerReady?.(api);
      },
      onError: err => {
        if (cancelled) return;
        setErrorDetail(err.message);
        setPhase('error');
      },
    });
    activeHandle = handle;
  };

  const triggerBuildAndMount = async (opts: {
    sessionIds: string[];
    campaignId?: string;
    title?: string;
    mode?: string;
    choreographyUrl?: string;
    layout?: LayoutMode;
  }): Promise<void> => {
    if (isServer || cancelled) return;
    setPhase('building');
    setErrorDetail(null);
    setStatusMessage(format(t`Indexing session recordings into replay canvas bundle…`));

    try {
      const res = await fetch('/api/v1/replay/canvas/build', {
        method: 'POST',
        credentials: 'include',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          ...(opts.campaignId ? { campaign_id: opts.campaignId } : {}),
          ...(opts.title ? { title: opts.title } : {}),
          ...(opts.sessionIds.length > 0 ? { session_ids: opts.sessionIds } : {}),
          mode: opts.mode === 'ahrc' ? 'ahrc' : 'directory',
          compression: 'gzip',
          wait: false,
        }),
      });
      if (!res.ok) {
        const text = await res.text().catch(() => '');
        throw new Error(text || `HTTP ${res.status} starting canvas replay build`);
      }

      let build = (await res.json()) as CanvasBuildStatusResponse;
      if (build.status === 'building') {
        build = await pollBuildUntilReady(build.status_url, fetch, () => cancelled);
      } else if (build.status === 'failed') {
        throw new Error(build.error ?? 'Canvas replay build failed');
      }

      if (cancelled) return;
      await mountTarget({
        ...(build.ahrc_url ? { ahrcUrl: build.ahrc_url } : { manifestUrl: build.manifest_url }),
        ...(opts.choreographyUrl ? { choreographyUrl: opts.choreographyUrl } : {}),
        ...(opts.layout ? { layout: opts.layout } : {}),
      });
    } catch (err) {
      if (cancelled) return;
      setErrorDetail(err instanceof Error ? err.message : String(err));
      setPhase('error');
    }
  };

  onMount(() => {
    if (isServer) return;

    const bundleId = firstParam(searchParams['bundle']);
    const manifestUrl = firstParam(searchParams['manifest']);
    const ahrcUrl = firstParam(searchParams['ahrc']);
    const choreographyUrl = firstParam(searchParams['choreography']);
    const campaignId = firstParam(searchParams['campaign']);
    const title = firstParam(searchParams['title']);
    const mode = firstParam(searchParams['mode']);
    const layout = parseLayout(firstParam(searchParams['layout']));
    const rawSessions = firstParam(searchParams['sessions']);
    const sessionIds = rawSessions
      ? rawSessions
          .split(',')
          .map(s => s.trim())
          .filter(Boolean)
      : [];

    if (title) {
      setBundleTitle(title);
    }

    if (ahrcUrl) {
      void mountTarget({
        ahrcUrl,
        ...(choreographyUrl ? { choreographyUrl } : {}),
        ...(layout ? { layout } : {}),
      });
    } else if (manifestUrl) {
      void mountTarget({
        manifestUrl,
        ...(choreographyUrl ? { choreographyUrl } : {}),
        ...(layout ? { layout } : {}),
      });
    } else if (bundleId) {
      const encoded = encodeURIComponent(bundleId);
      const resolvedTarget =
        mode === 'ahrc'
          ? { ahrcUrl: `/api/v1/replay/canvas/${encoded}/chunks/bundle.ahrc` }
          : { manifestUrl: `/api/v1/replay/canvas/${encoded}/manifest` };
      void mountTarget({
        ...resolvedTarget,
        ...(choreographyUrl ? { choreographyUrl } : {}),
        ...(layout ? { layout } : {}),
      });
    } else if (sessionIds.length > 0 || campaignId) {
      void triggerBuildAndMount({
        sessionIds,
        ...(campaignId ? { campaignId } : {}),
        ...(title ? { title } : {}),
        ...(mode ? { mode } : {}),
        ...(choreographyUrl ? { choreographyUrl } : {}),
        ...(layout ? { layout } : {}),
      });
    }
  });

  onCleanup(() => {
    cancelled = true;
    activeHandle?.dispose();
    activeHandle = null;
  });

  return (
    <main
      class="flex h-[calc(100vh-3.5rem)] min-h-0 flex-col bg-slate-950 text-slate-100"
      data-testid="replay-canvas-page"
    >
      <Title>{format(t`Infinite-Canvas Session Replay — Agent Harbor`)}</Title>
      <Meta
        name="description"
        content={format(
          t`Interactive multi-session infinite-canvas replay across fleet recordings`,
        )}
      />

      <header class="flex flex-none items-center justify-between gap-3 border-b border-slate-800 bg-slate-900/90 px-4 py-2">
        <div class="flex min-w-0 items-center gap-3">
          <A
            href="/dashboard"
            class="rounded border border-slate-700 bg-slate-800 px-2.5 py-1 text-xs font-medium text-slate-200 hover:bg-slate-700"
            data-testid="replay-canvas-back"
          >
            {format(t`Dashboard`)}
          </A>
          <h1 class="truncate text-sm font-semibold text-slate-100">
            {bundleTitle() ?? format(t`Infinite-Canvas Session Replay`)}
          </h1>
        </div>
        <button
          type="button"
          class="rounded border border-blue-500/50 bg-blue-600/20 px-2.5 py-1 text-xs font-medium text-blue-200 hover:bg-blue-600/30"
          data-testid="replay-canvas-build-all"
          onClick={() => void triggerBuildAndMount({ sessionIds: [] })}
        >
          {format(t`Index Local Recordings`)}
        </button>
      </header>

      <div class="relative min-h-0 flex-1 overflow-hidden">
        <div ref={mountContainer} class="h-full w-full" data-testid="replay-canvas-mount" />

        <Show when={phase() === 'idle'}>
          <div
            class="absolute inset-0 flex flex-col items-center justify-center gap-3 bg-slate-950/95 p-6 text-center"
            data-testid="replay-canvas-empty"
          >
            <p class="max-w-md text-sm text-slate-300">
              {format(
                t`Open a multi-session campaign from Fleet Campaigns or index local session recordings to explore them on the infinite canvas.`,
              )}
            </p>
            <button
              type="button"
              class="rounded-md bg-blue-600 px-4 py-2 text-xs font-semibold text-white hover:bg-blue-500"
              data-testid="replay-canvas-start-btn"
              onClick={() => void triggerBuildAndMount({ sessionIds: [] })}
            >
              {format(t`Build Replay from Recordings`)}
            </button>
          </div>
        </Show>

        <Show when={phase() === 'building'}>
          <div
            class="absolute inset-0 flex items-center justify-center bg-slate-950/90 text-xs text-slate-300"
            data-testid="replay-canvas-building"
          >
            {statusMessage()}
          </div>
        </Show>

        <Show when={phase() === 'error' && errorDetail()}>
          {detail => (
            <div
              role="alert"
              class="absolute inset-0 flex flex-col items-center justify-center gap-2 bg-slate-950/95 p-6 text-center"
              data-testid="replay-canvas-error"
            >
              <strong class="text-sm text-rose-400">
                {format(t`Unable to load canvas replay`)}
              </strong>
              <p class="max-w-lg font-mono text-xs text-rose-200">{detail()}</p>
            </div>
          )}
        </Show>
      </div>
    </main>
  );
}
