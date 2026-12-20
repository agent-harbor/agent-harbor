/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Verification test `test_webui_replay_canvas_route_ssr_and_task_link`
 * (`ICSR-AREQ9`, `ICSR-AREQ10`):
 *   - Verifies `/replay/canvas` renders SSR-safely without touching browser-only
 *     APIs (`window`/`WebGL2`).
 *   - Verifies client mount dynamically loads `@agent-harbor/canvas-replay`,
 *     hydrates a real multi-session replay bundle, and links Provenance
 *     Inspector sessions directly to `/tasks/{session_id}`.
 *   - Verifies campaign/session auto-build flow (`POST /api/v1/replay/canvas/build`)
 *     and the "Replay in Canvas" entry affordance in `TaskProgressViewer`.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import type { JSX } from 'solid-js';

import type { CanvasReplayControllerApi } from '@agent-harbor/canvas-replay';
import { createSyntheticReplayFixture } from '@agent-harbor/canvas-replay/fixtures';
import { TaskProgressViewer } from '@agent-harbor/webui-shared/components/task-details/TaskProgressViewer';

const searchParamsState = vi.hoisted(() => ({
  current: {} as Record<string, string>,
}));

vi.mock('@solidjs/router', () => ({
  A: (props: { href: string; class?: string; children?: JSX.Element; 'data-testid'?: string }) => (
    <a href={props.href} class={props.class} data-testid={props['data-testid']}>
      {props.children}
    </a>
  ),
  useSearchParams: () => [searchParamsState.current, vi.fn()],
}));

import ReplayCanvasRoute from '../replay/canvas';

describe('WebUI /replay/canvas route (ICSR-AREQ9, ICSR-AREQ10)', () => {
  const originalFetch = globalThis.fetch;

  beforeEach(() => {
    searchParamsState.current = {};
    window.history.replaceState(null, '', '/replay/canvas');
  });

  afterEach(() => {
    cleanup();
    globalThis.fetch = originalFetch;
    vi.restoreAllMocks();
  });

  it('test_webui_replay_canvas_route_ssr_and_task_link', async () => {
    // 1. SSR safety check: render route without triggering client mount or crashing
    //    when no bundle query params are present (matches initial SSR shell HTML).
    searchParamsState.current = {};
    const ssrRender = render(() => (
      <MetaProvider>
        <ReplayCanvasRoute />
      </MetaProvider>
    ));
    expect(screen.getByTestId('replay-canvas-page')).toBeTruthy();
    expect(screen.getByTestId('replay-canvas-mount')).toBeTruthy();
    expect(screen.getByTestId('replay-canvas-empty')).toBeTruthy();
    ssrRender.unmount();

    // 2. Client dynamic mount with real synthetic multi-session bundle served
    //    via `/api/v1/replay/canvas/{bundle_id}/manifest` + `/chunks/*`:
    const fixture = await createSyntheticReplayFixture({
      seed: 105,
      sessionCount: 4,
      chunksPerSession: 1,
      buildAhrc: false,
    });
    const targetSession = fixture.manifest.sessions[0]!;

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/replay/canvas/fleet-demo-4/manifest') {
        return new Response(JSON.stringify(fixture.manifest), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      const prefix = '/api/v1/replay/canvas/fleet-demo-4/';
      if (url.startsWith(prefix)) {
        const rel = url.slice(prefix.length);
        const bytes = fixture.files.get(rel);
        if (bytes) {
          return new Response(bytes as Uint8Array<ArrayBuffer>, { status: 200 });
        }
      }
      return new Response('not found', { status: 404 });
    }) as unknown as typeof fetch;

    searchParamsState.current = { bundle: 'fleet-demo-4' };

    let playerApi: CanvasReplayControllerApi | null = null;
    render(() => (
      <MetaProvider>
        <ReplayCanvasRoute
          onPlayerReady={api => {
            playerApi = api;
          }}
        />
      </MetaProvider>
    ));

    // Wait for dynamic import + chunk loader + initial render frame.
    await waitFor(
      () => {
        expect(playerApi).not.toBeNull();
        expect(screen.getByTestId('ah-canvas-replay-root')).toHaveAttribute(
          'data-replay-ready',
          'true',
        );
      },
      { timeout: 5000 },
    );

    // Open Provenance Inspector on the first session and verify direct `/tasks/{session_id}` link.
    playerApi!.selectSession(targetSession.session_id, true);

    const taskLink = await screen.findByTestId('ah-task-details-link');
    expect(taskLink.getAttribute('href')).toBe(
      `/tasks/${encodeURIComponent(targetSession.session_id)}`,
    );
    expect(screen.getByTestId('ah-provenance-session-id').textContent).toBe(
      targetSession.session_id,
    );
  });

  it('triggers POST /api/v1/replay/canvas/build when opened with campaign/session params', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 202,
      sessionCount: 2,
      chunksPerSession: 1,
      buildAhrc: false,
    });
    const buildRequests: Array<{ url: string; body: unknown }> = [];

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/replay/canvas/build' && init?.method === 'POST') {
        buildRequests.push({
          url,
          body: init.body ? JSON.parse(String(init.body)) : null,
        });
        return new Response(
          JSON.stringify({
            bundle_id: 'camp-build-1',
            status: 'ready',
            manifest_url: '/api/v1/replay/canvas/camp-build-1/manifest',
            chunks_base_url: '/api/v1/replay/canvas/camp-build-1/chunks',
            status_url: '/api/v1/replay/canvas/camp-build-1/status',
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url === '/api/v1/replay/canvas/camp-build-1/manifest') {
        return new Response(JSON.stringify(fixture.manifest), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      const prefix = '/api/v1/replay/canvas/camp-build-1/';
      if (url.startsWith(prefix)) {
        const bytes = fixture.files.get(url.slice(prefix.length));
        if (bytes) {
          return new Response(bytes as Uint8Array<ArrayBuffer>, { status: 200 });
        }
      }
      return new Response('not found', { status: 404 });
    }) as unknown as typeof fetch;

    searchParamsState.current = {
      campaign: 'camp-grip',
      sessions: 'sess-1,sess-2',
      title: 'GRIP Build',
    };

    render(() => (
      <MetaProvider>
        <ReplayCanvasRoute />
      </MetaProvider>
    ));

    await waitFor(
      () => {
        expect(screen.getByTestId('ah-canvas-replay-root')).toHaveAttribute(
          'data-replay-ready',
          'true',
        );
      },
      { timeout: 5000 },
    );

    expect(buildRequests).toHaveLength(1);
    expect(buildRequests[0]!.body).toMatchObject({
      campaign_id: 'camp-grip',
      session_ids: ['sess-1', 'sess-2'],
      title: 'GRIP Build',
    });
  });

  it('renders Replay in Canvas entry affordance on Fleet Campaign TaskProgressViewer', () => {
    render(() => (
      <TaskProgressViewer
        isOpen={true}
        onClose={vi.fn()}
        taskName="GRIP Autonomous Build"
        milestones={[]}
        sessions={[
          {
            id: 'sess-001',
            name: 'Coordinator',
            parentIds: [],
            depth: 0,
            role: 'coordinator',
            status: 'completed',
          },
          {
            id: 'sess-002',
            name: 'Implementer',
            parentIds: ['sess-001'],
            depth: 1,
            role: 'implementation',
            status: 'running',
          },
        ]}
        currentSessionId="sess-001"
        onNavigate={vi.fn()}
        replayInCanvasHref="/replay/canvas?sessions=sess-001%2Csess-002&title=GRIP+Autonomous+Build"
      />
    ));

    const link = screen.getByTestId('replay-in-canvas-link');
    expect(link.getAttribute('href')).toBe(
      '/replay/canvas?sessions=sess-001%2Csess-002&title=GRIP+Autonomous+Build',
    );
    expect(link.textContent).toContain('Replay in Canvas');
  });
});
