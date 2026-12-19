/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the new-conversation page's live Fleet State Dashboard sidebar,
 * right-side contextual "Send in background" status bar shortcut, immediate
 * live left-sidebar updates on `sendAndStay`, and zero feature-ad copy.
 */

import { MetaProvider } from '@solidjs/meta';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { ActivityFrame } from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import { AppFrame } from '../../../components/layout/AppFrame';
import type {
  ActivitySink,
  FleetPulseServices,
} from '../../../components/fleet-pulse/fleet-pulse-services';
import { createStandInFleetPulseServices } from '../../../stand-ins/fleet-pulse';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import { createStandInHomeFleetServices } from '../../../stand-ins/home-fleet';
import { createFixtureLaunch } from '../../../stand-ins/home-launch';
import {
  createStandInLifecycle,
  createStandInWorkspaceSidebarServices,
} from '../../../stand-ins/sidebar';
import { StorybookProviders } from '../../../stories/MockProviders';
import { HomePageView } from '../HomePageView';
import { createHomePageVM, type HomePageVM } from '../home-page-vm';
import type { HomeServices } from '../services';

afterEach(() => cleanup());

const FORBIDDEN_MARKETING_PATTERNS = [
  /routing agent/i,
  /cow sandbox/i,
  /manager place/i,
  /routing & manager pipeline/i,
  /automatic\s*·\s*zero config/i,
  /auto-balanced\s*·\s*0 rate-limit stalls/i,
  /unnamed fleet/i,
];

describe('New Conversation live Fleet sidebar & contextual status bar', () => {
  it('renders live Fleet metrics, machines, and accounts with zero feature-ad copy', async () => {
    const api = createFixtureHomeApi({ replyDelayMs: 0 });
    const navigate = vi.fn();
    const fleet = createStandInHomeFleetServices();
    const [conversationId] = createSignal<string | undefined>(undefined);

    const services: HomeServices = {
      api,
      navigate,
      pollMs: 0,
      sidebar: createStandInWorkspaceSidebarServices({ tree: api, navigate }),
      fleet,
    };

    render(() => (
      <MetaProvider>
        <HomePageView vm={createHomePageVM(services, { conversationId })} />
      </MetaProvider>
    ));

    await screen.findByTestId('home-fleet-sidebar');
    expect(
      within(screen.getByTestId('home-new-conversation')).getByRole('heading', { level: 1 })
        .textContent,
    ).toBe('What should your fleet work on?');
    expect(screen.getByTestId('fleet-metric-working')).toBeTruthy();
    expect(screen.getByTestId('fleet-metric-waiting')).toBeTruthy();
    expect(screen.getByTestId('fleet-metric-queued')).toBeTruthy();
    expect(await screen.findByTestId('fleet-sidebar-throughput')).toBeTruthy();

    await waitFor(() =>
      expect(screen.getAllByTestId('fleet-machine-row').length).toBeGreaterThanOrEqual(4),
    );
    await waitFor(() =>
      expect(screen.getAllByTestId('fleet-account-row').length).toBeGreaterThanOrEqual(3),
    );

    const fullText = document.body.textContent ?? '';
    for (const pattern of FORBIDDEN_MARKETING_PATTERNS) {
      expect(fullText).not.toMatch(pattern);
    }
  });

  it('reacts live when fleet pulse frames, servers, and account limits update', async () => {
    const api = createFixtureHomeApi({ replyDelayMs: 0 });
    const navigate = vi.fn();
    const fleet = createStandInHomeFleetServices();

    let activitySink: ActivitySink | undefined;
    const basePulse = createStandInFleetPulseServices({ scenario: 'onTarget' });
    const livePulse: FleetPulseServices = {
      ...basePulse,
      subscribeActivity: sink => {
        activitySink = sink;
        return basePulse.subscribeActivity(sink);
      },
    };

    let vm!: HomePageVM;
    const [conversationId] = createSignal<string | undefined>(undefined);
    const services: HomeServices = {
      api,
      navigate,
      pollMs: 0,
      sidebar: createStandInWorkspaceSidebarServices({
        tree: api,
        navigate,
        fleetServices: livePulse,
      }),
      fleet,
    };

    render(() => {
      vm = createHomePageVM(services, { conversationId });
      return (
        <MetaProvider>
          <HomePageView vm={vm} />
        </MetaProvider>
      );
    });

    await waitFor(() =>
      expect(screen.getAllByTestId('fleet-machine-row').length).toBeGreaterThan(0),
    );
    await waitFor(() =>
      expect(screen.getAllByTestId('fleet-account-row').length).toBeGreaterThan(0),
    );

    // Push a live SSE activity frame with updated active agents & throughput.
    const nextFrame: ActivityFrame = {
      activeAgents: 19,
      tokensPerSec: 5200,
      targetTokensPerSec: 3900,
      scope: 'fleet',
      executors: [
        { deviceName: 'build-01', activeAgents: 11, tokensPerSec: 3100, online: true },
        { deviceName: 'gpu-01', activeAgents: 8, tokensPerSec: 2100, online: true },
      ],
    };
    activitySink!.frame(nextFrame);

    await waitFor(() => {
      expect(screen.getByTestId('fleet-metric-working').textContent).toContain('19');
      expect(screen.getByTestId('fleet-sidebar-throughput').textContent).toContain('5.2k');
    });

    // Push a live SSE account limits update (100% exhausted -> Limited).
    fleet.emitAccounts([
      {
        account_id: 'claude:live-pool',
        agent: 'claude',
        name: 'live-pool',
        limit_provider: 'anthropic',
        plan_tier: 'max_20x',
        signed_in: 'signed_in',
        availability: {
          state: 'at',
          available_at_ms: Date.now() + 25 * 60_000,
          reason: 'rolling_5h',
          stale: false,
        },
        windows: [
          {
            window_kind: 'rolling_5h',
            scope: '',
            label: null,
            used_percent: 100,
            used: null,
            limit_value: null,
            unit: null,
            status: 'exhausted',
            reset_at_ms: Date.now() + 25 * 60_000,
            window_seconds: 18_000,
            observed_at_ms: Date.now(),
            freshness: 'fresh',
            source: 'proxy_header',
            source_detail: null,
            device_id: 'hub',
          },
        ],
        credentials: [],
        collectors: [],
        no_limit_source: false,
      },
    ]);

    await waitFor(() => {
      const row = screen.getByTestId('fleet-account-row');
      expect(row.getAttribute('data-account')).toBe('claude:live-pool');
      expect(row.getAttribute('data-status')).toBe('limited');
      expect(within(row).getByTestId('fleet-account-headroom').textContent).toMatch(/Limited/i);
    });

    // Update servers and refresh -> newly connected server appears live.
    fleet.setServers([
      { name: 'tokyo-worker-09', url: 'https://tokyo-09.fleet.example', state: 'online' },
    ]);
    await vm.fleetSidebar.refresh();
    await waitFor(() =>
      expect(
        document.querySelector('[data-testid="fleet-machine-row"][data-machine="tokyo-worker-09"]'),
      ).toBeTruthy(),
    );
  });

  it('toggles, hides, shows, and maximizes the Fleet sidebar via the right top-bar toggle', async () => {
    const api = createFixtureHomeApi({ replyDelayMs: 0 });
    const navigate = vi.fn();
    const [conversationId] = createSignal<string | undefined>(undefined);
    const services: HomeServices = {
      api,
      navigate,
      pollMs: 0,
      sidebar: createStandInWorkspaceSidebarServices({ tree: api, navigate }),
      fleet: createStandInHomeFleetServices(),
    };

    render(() => (
      <MetaProvider>
        <HomePageView vm={createHomePageVM(services, { conversationId })} />
      </MetaProvider>
    ));

    expect(await screen.findByTestId('home-fleet-sidebar')).toBeTruthy();
    const toggle = screen.getByTestId('task-details-right-sidebar-toggle');
    expect(toggle.getAttribute('aria-label')).toContain('Toggle the fleet sidebar');

    // Hide the Fleet sidebar.
    fireEvent.click(toggle);
    expect(screen.queryByTestId('home-fleet-sidebar')).toBeNull();

    // Show it again.
    fireEvent.click(toggle);
    expect(await screen.findByTestId('home-fleet-sidebar')).toBeTruthy();

    // Maximize via double-click, restore via click.
    fireEvent.dblClick(toggle);
    expect(screen.getByTestId('home-page').getAttribute('data-expanded')).toBe('right');
    fireEvent.click(toggle);
    expect(screen.getByTestId('home-page').getAttribute('data-expanded')).toBeNull();
  });

  it('immediately shows backgrounded sessions in WorkspaceSidebar and updates their state live', async () => {
    const api = createFixtureHomeApi({ replyDelayMs: 0 });
    const lifecycle = createStandInLifecycle(api);
    const navigate = vi.fn();
    const launch = createFixtureLaunch();
    const [conversationId] = createSignal<string | undefined>(undefined);

    const services: HomeServices = {
      api,
      navigate,
      pollMs: 0,
      sidebar: createStandInWorkspaceSidebarServices({
        tree: api,
        lifecycle,
        navigate,
      }),
      launch,
      fleet: createStandInHomeFleetServices(),
    };

    render(() => (
      <MetaProvider>
        <HomePageView vm={createHomePageVM(services, { conversationId })} />
      </MetaProvider>
    ));

    const leftSidebar = await screen.findByTestId('left-sidebar');
    // No "Sent from this page" box initially.
    expect(screen.queryByTestId('home-fired')).toBeNull();

    // Fire a backgrounded Manager conversation with Ctrl+Enter.
    const input = screen.getByTestId('instructions-input') as HTMLTextAreaElement;
    fireEvent.input(input, { target: { value: 'Audit fleet failover timeouts' } });
    fireEvent.keyDown(input, { key: 'Enter', ctrlKey: true });

    // Appears below composer AND immediately in the left sidebar.
    await waitFor(() => expect(screen.getByTestId('home-fired')).toBeTruthy());
    await waitFor(() => expect(leftSidebar.textContent).toContain('Audit fleet failover timeouts'));

    // Switch Send to -> Coding task and fire a backgrounded coding task.
    fireEvent.click(screen.getByTestId('options-button'));
    fireEvent.click(await screen.findByTestId('launch-send-to-coding-task'));
    fireEvent.click(screen.getByTestId('launch-options-apply'));

    fireEvent.input(input, { target: { value: 'Fix flaky websocket reconnect' } });
    fireEvent.keyDown(input, { key: 'Enter', ctrlKey: true });

    // The launched session immediately appears in the left sidebar with status="starting".
    const launchedRow = await waitFor(() => {
      const row = leftSidebar.querySelector('[data-node="session"][data-id="sess-launched-1"]');
      if (!row) throw new Error('session not in sidebar yet');
      return row;
    });
    expect(launchedRow.getAttribute('data-status')).toBe('starting');

    // When a live lifecycle event transitions the session to running, BOTH the
    // left sidebar row AND the fired status row update live.
    lifecycle.setStatus('sess-launched-1', 'running');
    await waitFor(() => expect(launchedRow.getAttribute('data-status')).toBe('running'));
    await waitFor(() =>
      expect(screen.getAllByTestId('home-fired-state')[0]!.textContent).toBe('Running'),
    );

    // Completing the session moves it out of Active Branches (into History)
    // and updates the fired row status live to "Completed".
    lifecycle.setStatus('sess-launched-1', 'completed');
    await waitFor(() =>
      expect(screen.getAllByTestId('home-fired-state')[0]!.textContent).toBe('Completed'),
    );
    await waitFor(() =>
      expect(
        leftSidebar.querySelector('[data-node="session"][data-id="sess-launched-1"]'),
      ).toBeNull(),
    );
  });

  it('shows Send in background contextually on the right side of the status bar ONLY on the new-conversation page', async () => {
    const api = createFixtureHomeApi({ replyDelayMs: 0 });
    const navigate = vi.fn();
    const [conversationId, setConversationId] = createSignal<string | undefined>(undefined);
    const history = createMemoryHistory();
    history.set({ value: '/' });

    const services: HomeServices = {
      api,
      navigate,
      pollMs: 0,
      sidebar: createStandInWorkspaceSidebarServices({ tree: api, navigate }),
      fleet: createStandInHomeFleetServices(),
    };

    render(() => (
      <MetaProvider>
        <StorybookProviders>
          <MemoryRouter history={history}>
            <Route
              path="/"
              component={() => (
                <AppFrame>
                  <HomePageView vm={createHomePageVM(services, { conversationId })} />
                </AppFrame>
              )}
            />
          </MemoryRouter>
        </StorybookProviders>
      </MetaProvider>
    ));

    const footerRight = await screen.findByTestId('app-footer-right');
    await waitFor(() => {
      const btn = within(footerRight).getByTestId('shortcut-send-and-stay');
      expect(btn.textContent).toContain('Send in background');
    });
    // Ensure there is only ONE Send in background button (no duplication).
    expect(screen.getAllByTestId('shortcut-send-and-stay')).toHaveLength(1);
    // And no inline "Send & stay" button inside InstructionsCard.
    expect(
      within(screen.getByTestId('instructions-card')).queryByText(
        /send & stay|send in background/i,
      ),
    ).toBeNull();

    // Switching into an existing conversation removes the contextual shortcut.
    setConversationId('conv-areq-ledger');
    // Move focus to the conversation's composer so Footer re-evaluates focus context.
    const composer = await screen.findByTestId('instructions-input');
    composer.focus();
    fireEvent.focusIn(composer);

    await waitFor(() => expect(screen.queryByTestId('shortcut-send-and-stay')).toBeNull());
  });
});
