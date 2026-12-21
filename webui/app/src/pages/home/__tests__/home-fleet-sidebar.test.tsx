/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the New Conversation Capacity Dashboard (`HomeFleetSidebar`),
 * aggregated provider-type inference concurrency, one-click cloud-fit execution
 * target picker, Task-Details-parity composer, live SSE launched task rows
 * (status + slug + current activity), and hover CoW/CPU/RAM weight-shape tooltip
 * (specs/Design-System/WebUI/home.md HOME-50..53).
 */

import { MetaProvider } from '@solidjs/meta';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { TASK_EXECUTION_TARGET_LABEL } from '@agent-harbor/rest-client';
import type { ActivityFrame } from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import { AppFrame } from '../../../components/layout/AppFrame';
import type {
  ActivitySink,
  FleetPulseServices,
} from '../../../components/fleet-pulse/fleet-pulse-services';
import { createStandInFleetPulseServices } from '../../../stand-ins/fleet-pulse';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import {
  createStandInHomeFleetServices,
  createStandInTaskTelemetry,
  LARGE_MONOREPO_FOOTPRINT,
  STANDARD_WORKSPACE_FOOTPRINT,
} from '../../../stand-ins/home-fleet';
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

describe('New Conversation Capacity Dashboard, Composer Parity & Live Task Telemetry', () => {
  it('opens Capacity Dashboard by default, aggregates inference by provider type, and shows zero personal account rows or feature-ad copy', async () => {
    const api = createFixtureHomeApi({ replyDelayMs: 0 });
    const navigate = vi.fn();
    const fleet = createStandInHomeFleetServices({ workspaceFootprint: LARGE_MONOREPO_FOOTPRINT });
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

    const sidebar = await screen.findByTestId('home-fleet-sidebar');
    expect(
      within(screen.getByTestId('home-new-conversation')).getByRole('heading', { level: 1 })
        .textContent,
    ).toBe('What should your fleet work on?');
    expect(screen.getByTestId('fleet-metric-working')).toBeTruthy();
    expect(screen.getByTestId('fleet-metric-waiting')).toBeTruthy();
    expect(screen.getByTestId('fleet-metric-queued')).toBeTruthy();
    expect(await screen.findByTestId('fleet-sidebar-throughput')).toBeTruthy();

    // Aggregated provider types (Claude, Codex, Gemini, OpenCode) with advisable concurrency
    await waitFor(() =>
      expect(screen.getAllByTestId('fleet-inference-type-row').length).toBeGreaterThanOrEqual(4),
    );
    expect(screen.queryByTestId('fleet-account-row')).toBeNull();
    expect(sidebar.textContent).toContain('Claude');
    expect(sidebar.textContent).toContain('Codex');
    expect(sidebar.textContent).toContain('Gemini');
    expect(sidebar.textContent).toContain('OpenCode');
    expect(sidebar.textContent).toMatch(/up to ~\d+ concurrent/i);

    // Local fleet headroom + nodes
    await waitFor(() =>
      expect(screen.getAllByTestId('fleet-machine-row').length).toBeGreaterThanOrEqual(4),
    );
    expect(screen.getByTestId('fleet-local-headroom').textContent).toMatch(
      /~\d+ more sessions fit right now/i,
    );

    const fullText = document.body.textContent ?? '';
    for (const pattern of FORBIDDEN_MARKETING_PATTERNS) {
      expect(fullText).not.toMatch(pattern);
    }
  });

  it('evaluates cloud-fit verdicts for large monorepos and syncs one-click execution target selection with the composer', async () => {
    const api = createFixtureHomeApi({ replyDelayMs: 0 });
    const navigate = vi.fn();
    const fleet = createStandInHomeFleetServices({ workspaceFootprint: LARGE_MONOREPO_FOOTPRINT });
    const baseLaunch = createFixtureLaunch();
    const createTaskSpy = vi.fn(baseLaunch.createTask);
    const launch = { ...baseLaunch, createTask: createTaskSpy };
    const [conversationId] = createSignal<string | undefined>(undefined);

    const services: HomeServices = {
      api,
      navigate,
      pollMs: 0,
      sidebar: createStandInWorkspaceSidebarServices({ tree: api, navigate }),
      fleet,
      launch,
    };

    render(() => (
      <MetaProvider>
        <HomePageView vm={createHomePageVM(services, { conversationId })} />
      </MetaProvider>
    ));

    // Upstream clouds overflow the 44.5 GiB disk / 20.4 GiB RAM monorepo
    const claudeWeb = (await screen.findByTestId(
      'execution-target-claude-code-web',
    )) as HTMLButtonElement;
    const codexCloud = screen.getByTestId('execution-target-codex-cloud') as HTMLButtonElement;
    const cursorCloud = screen.getByTestId('execution-target-cursor-cloud') as HTMLButtonElement;
    const ahCloud = screen.getByTestId('execution-target-agent-harbor-cloud') as HTMLButtonElement;

    expect(claudeWeb.disabled).toBe(true);
    expect(claudeWeb.getAttribute('data-verdict')).toBe('does_not_fit');
    expect(claudeWeb.textContent).toMatch(/Doesn't fit/i);
    expect(claudeWeb.textContent).toMatch(/30 GiB disk/i);

    expect(codexCloud.disabled).toBe(true);
    expect(cursorCloud.disabled).toBe(true);

    // Agent Harbor Cloud (16 vCPU / 64 GiB / 250 GiB CoW NVMe) fits cleanly
    expect(ahCloud.disabled).toBe(false);
    expect(ahCloud.getAttribute('data-verdict')).toBe('fits');
    expect(ahCloud.textContent).toMatch(/Fits/);

    // Composer starts on Your Fleet
    const composerBadge = screen.getByTestId('composer-execution-target');
    expect(composerBadge.getAttribute('data-target-id')).toBe('local-fleet');
    expect(composerBadge.textContent).toContain('Your Fleet');

    // One click on Agent Harbor Cloud selects it and syncs the composer badge immediately
    fireEvent.click(ahCloud);
    await waitFor(() => {
      expect(ahCloud.getAttribute('data-selected')).toBe('true');
      expect(screen.getByTestId('composer-execution-target').getAttribute('data-target-id')).toBe(
        'agent-harbor-cloud',
      );
      expect(screen.getByTestId('composer-execution-target').textContent).toContain(
        'Agent Harbor Cloud',
      );
    });

    // Launching a coding task attaches the selected execution target label
    fireEvent.click(screen.getByTestId('options-button'));
    fireEvent.click(await screen.findByTestId('launch-send-to-coding-task'));
    fireEvent.click(screen.getByTestId('launch-options-apply'));

    const input = screen.getByTestId('instructions-input') as HTMLTextAreaElement;
    fireEvent.input(input, { target: { value: 'Run full monorepo cargo check' } });
    fireEvent.keyDown(input, { key: 'Enter', ctrlKey: true });

    await waitFor(() => expect(createTaskSpy).toHaveBeenCalledTimes(1));
    const req = createTaskSpy.mock.calls[0]![0];
    expect(req.labels?.[TASK_EXECUTION_TARGET_LABEL]).toBe('agent-harbor-cloud');
  });

  it('allows selecting upstream clouds when the active workspace fits their envelope', async () => {
    const api = createFixtureHomeApi({ replyDelayMs: 0 });
    const navigate = vi.fn();
    const fleet = createStandInHomeFleetServices({
      workspaceFootprint: STANDARD_WORKSPACE_FOOTPRINT,
    });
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

    const claudeWeb = (await screen.findByTestId(
      'execution-target-claude-code-web',
    )) as HTMLButtonElement;
    expect(claudeWeb.disabled).toBe(false);
    expect(claudeWeb.getAttribute('data-verdict')).toBe('fits');

    fireEvent.click(claudeWeb);
    await waitFor(() =>
      expect(screen.getByTestId('composer-execution-target').getAttribute('data-target-id')).toBe(
        'claude-code-web',
      ),
    );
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
      expect(screen.getAllByTestId('fleet-inference-type-row').length).toBeGreaterThan(0),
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

    // Push a live SSE account limits update (all Claude accounts exhausted -> At limit).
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
      const row = screen.getByTestId('fleet-inference-type-row');
      expect(row.getAttribute('data-provider-type')).toBe('claude');
      expect(row.getAttribute('data-advisable')).toBe('0');
      expect(within(row).getByTestId('fleet-inference-concurrency').textContent).toMatch(
        /At limit/i,
      );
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

  it('toggles, hides, shows, and maximizes the Capacity sidebar via the right top-bar toggle', async () => {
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

    // Hide the Capacity sidebar.
    fireEvent.click(toggle);
    expect(screen.queryByTestId('home-fleet-sidebar')).toBeNull();

    // Clicking the composer execution target badge re-opens it in one click.
    fireEvent.click(screen.getByTestId('composer-execution-target'));
    expect(await screen.findByTestId('home-fleet-sidebar')).toBeTruthy();

    // Maximize via double-click, restore via click.
    fireEvent.dblClick(toggle);
    expect(screen.getByTestId('home-page').getAttribute('data-expanded')).toBe('right');
    fireEvent.click(toggle);
    expect(screen.getByTestId('home-page').getAttribute('data-expanded')).toBeNull();
  });

  it('renders launched task rows with status indicator, kebab-case slug, live SSE activity, and hover CoW/weight-shape tooltip', async () => {
    const api = createFixtureHomeApi({ replyDelayMs: 0 });
    const lifecycle = createStandInLifecycle(api);
    const telemetry = createStandInTaskTelemetry();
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
      subscribeSessionEvents: telemetry.subscribeSessionEvents,
      getSessionResourceMetrics: telemetry.getSessionResourceMetrics,
    };

    render(() => (
      <MetaProvider>
        <HomePageView vm={createHomePageVM(services, { conversationId })} />
      </MetaProvider>
    ));

    const leftSidebar = await screen.findByTestId('left-sidebar');
    // No "Sent from this page" box initially.
    expect(screen.queryByTestId('home-fired')).toBeNull();

    // Switch Send to -> Coding task and fire a backgrounded coding task.
    fireEvent.click(screen.getByTestId('options-button'));
    fireEvent.click(await screen.findByTestId('launch-send-to-coding-task'));
    fireEvent.click(screen.getByTestId('launch-options-apply'));

    const input = screen.getByTestId('instructions-input') as HTMLTextAreaElement;
    fireEvent.input(input, { target: { value: 'Fix flaky websocket reconnect' } });
    fireEvent.keyDown(input, { key: 'Enter', ctrlKey: true });

    // Appears in "Sent from this page" with status indicator + kebab-case slug
    const row = await screen.findByTestId('home-fired-row');
    expect(row.getAttribute('data-slug')).toBe('fix-flaky-websocket-reconnect');
    expect(within(row).getByTestId('home-fired-status-dot')).toBeTruthy();

    // Live SSE workspace ready event updates the row's current activity
    await waitFor(() => expect(within(row).getByTestId('home-fired-link')).toBeTruthy());
    telemetry.emitEvent('sess-launched-1', {
      type: 'workspace',
      status: 'ready',
      working_copy_mode: 'overlay',
      duration_ms: 8,
    });
    await waitFor(() =>
      expect(within(row).getByTestId('home-fired-state').textContent).toBe(
        'CoW workspace ready · 8ms',
      ),
    );

    // Live SSE file edit event updates the row's current activity
    telemetry.emitEvent('sess-launched-1', {
      type: 'file_edit',
      file_path: 'crates/ah-rest-server/src/server.rs',
    });
    await waitFor(() =>
      expect(within(row).getByTestId('home-fired-state').textContent).toBe('Editing src/server.rs'),
    );

    // Hovering over the launched row opens the CoW storage + CPU/RAM weight-shape tooltip
    fireEvent.mouseEnter(row);
    const tooltip = await screen.findByTestId('task-resource-tooltip');
    expect(within(tooltip).getByTestId('tooltip-cow-delta').textContent).toContain('14.2 MiB');
    expect(within(tooltip).getByTestId('tooltip-cow-delta').textContent).toContain('18.4 GiB');
    expect(within(tooltip).getByTestId('tooltip-cpu-time').textContent).toContain('18.4s CPU');
    expect(within(tooltip).getByTestId('tooltip-peak-memory').textContent).toContain('1.14 GiB');
    expect(within(tooltip).getByTestId('tooltip-cpu-weight-shape')).toBeTruthy();
    expect(within(tooltip).getByTestId('tooltip-ram-weight-shape')).toBeTruthy();

    // Leaving the row dismisses the tooltip
    fireEvent.mouseLeave(row);
    await waitFor(() => expect(screen.queryByTestId('task-resource-tooltip')).toBeNull());

    // Completing the session updates status to Completed and removes from active branches
    lifecycle.setStatus('sess-launched-1', 'completed');
    await waitFor(() =>
      expect(within(row).getByTestId('home-fired-state').textContent).toBe('Completed'),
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
    expect(screen.getAllByTestId('shortcut-send-and-stay')).toHaveLength(1);
    expect(
      within(screen.getByTestId('instructions-card')).queryByText(
        /send & stay|send in background/i,
      ),
    ).toBeNull();

    // Switching into an existing conversation removes the contextual shortcut.
    setConversationId('conv-areq-ledger');
    const composer = await screen.findByTestId('instructions-input');
    composer.focus();
    fireEvent.focusIn(composer);

    await waitFor(() => expect(screen.queryByTestId('shortcut-send-and-stay')).toBeNull());
  });
});
