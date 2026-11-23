/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ9 (specs/WebUI-Testing-Architecture.md), slice 1: the dashboard is a
 * View driven by a ViewModel, and the ViewModel reaches the world only through
 * its services. The View and ViewModel run over fake services here, with no
 * network: what the three dashboard routes differ in (where the data comes from,
 * how teams are chosen, whether the plugin inbox exists) is entirely in the
 * services, so these tests describe each of those configurations by the
 * services that make it.
 *
 * Mocks, and why: the services (the point of the design), `TaskFeed` (it has
 * its own tests and reads three app-wide contexts; here the question is only
 * what the View hands it) and `LivePluginInbox` (it opens an event stream when
 * it renders; here the question is only whether it is rendered, and with what).
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

const taskFeedProps = vi.hoisted(() => ({
  latest: undefined as Record<string, unknown> | undefined,
}));
const pluginProps = vi.hoisted(() => ({
  latest: undefined as Record<string, unknown> | undefined,
}));

vi.mock('../../components/task-feed/TaskFeed', () => ({
  TaskFeed: (props: Record<string, unknown>) => {
    taskFeedProps.latest = props;
    return <div data-testid="task-feed" />;
  },
}));
vi.mock('../../components/plugins/LivePluginInbox', () => ({
  default: (props: Record<string, unknown>) => {
    pluginProps.latest = props;
    return <div data-testid="live-plugin-inbox" />;
  },
}));

import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';

import { AppFrame } from '../../components/layout/AppFrame';
import { StorybookProviders } from '../../stories/MockProviders';
import { FakeInboxProvider } from '../../stories/fixtures/inbox';
import { DashboardPageView } from '../dashboard/DashboardPageView';
import { createDashboardPageVM } from '../dashboard/dashboard-page-vm';
import type { DashboardServices } from '../dashboard/services';

afterEach(() => {
  cleanup();
  taskFeedProps.latest = undefined;
  pluginProps.latest = undefined;
});

const TASKS = { tasks: [{ id: 't1' }], total: 1 } as never;
const SESSIONS = { items: [{ id: 's1' }], total: 1 } as never;
const DRAFTS = [{ id: 'd1', updatedAt: 'x' }] as never;
const AGENTS = { items: [{ type: 'claude', versions: ['opus-4-6', 'sonnet'] }] } as never;

/** Services whose reads the test settles by hand. Everything is optional, as in the three routes. */
function fakeServices(overrides: Partial<DashboardServices> = {}) {
  const [tasks, setTasks] = createSignal<unknown>(undefined);
  const [sessions, setSessions] = createSignal<unknown>(undefined);
  const [drafts, setDrafts] = createSignal<unknown>(undefined);
  const [agents, setAgents] = createSignal<unknown>(undefined);
  const services: DashboardServices = {
    data: {
      tasks: tasks as never,
      sessions: sessions as never,
      drafts: drafts as never,
      agents: agents as never,
    },
    ...overrides,
  };
  return {
    services,
    settleAll: () => {
      setTasks(TASKS);
      setSessions(SESSIONS);
      setDrafts(DRAFTS);
      setAgents(AGENTS);
    },
    setTasks,
    setSessions,
    setDrafts,
    setAgents,
  };
}

function renderPage(services: DashboardServices) {
  return render(() => (
    <MetaProvider>
      <DashboardPageView vm={createDashboardPageVM(services)} />
    </MetaProvider>
  ));
}

describe('dashboard View and ViewModel over fake services', () => {
  it('wta_areq9_dashboard_shows_loading_until_every_read_has_settled', () => {
    const fake = fakeServices();
    renderPage(fake.services);
    expect(screen.queryByTestId('dashboard-loading')).not.toBeNull();
    expect(screen.queryByTestId('task-feed')).toBeNull();

    fake.setTasks(TASKS);
    fake.setSessions(SESSIONS);
    fake.setDrafts(DRAFTS);
    // The agents read has not settled: still loading.
    expect(screen.queryByTestId('task-feed')).toBeNull();

    fake.setAgents(AGENTS);
    expect(screen.queryByTestId('dashboard-loading')).toBeNull();
    expect(screen.queryByTestId('task-feed')).not.toBeNull();
  });

  it('wta_areq9_dashboard_view_model_reads_only_through_its_services', () => {
    // With no network at all, the page still renders from what the services answer.
    const fetchSpy = vi.fn(() => {
      throw new Error('the dashboard reached the network');
    });
    vi.stubGlobal('fetch', fetchSpy);
    try {
      const fake = fakeServices();
      fake.settleAll();
      renderPage(fake.services);
      expect(taskFeedProps.latest?.['initialTasks']).toBe(TASKS);
      expect(taskFeedProps.latest?.['initialSessions']).toBe(SESSIONS);
      expect(taskFeedProps.latest?.['initialDrafts']).toBe(DRAFTS);
      expect(fetchSpy).not.toHaveBeenCalled();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('wta_areq9_dashboard_names_the_models_of_the_agents_it_read', () => {
    const fake = fakeServices();
    fake.settleAll();
    renderPage(fake.services);
    expect(taskFeedProps.latest?.['availableModels']).toEqual(['Claude opus 4 6', 'Claude sonnet']);
  });

  it('wta_areq9_a_dashboard_without_an_agents_read_does_not_wait_for_one_or_name_models', () => {
    // The server-rendered route has no agents read.
    const fake = fakeServices();
    delete (fake.services.data as { agents?: unknown }).agents;
    fake.setTasks(TASKS);
    fake.setSessions(SESSIONS);
    fake.setDrafts(DRAFTS);
    renderPage(fake.services);
    expect(screen.queryByTestId('task-feed')).not.toBeNull();
    expect('availableModels' in (taskFeedProps.latest ?? {})).toBe(false);
  });

  it('wta_areq9_dashboard_hands_the_repository_catalog_to_the_feed_only_when_there_is_one', () => {
    const catalog = { marker: 'catalog' } as never;
    const withCatalog = fakeServices({ repositoryCatalog: catalog });
    withCatalog.settleAll();
    renderPage(withCatalog.services);
    expect(taskFeedProps.latest?.['repositoryCatalog']).toBe(catalog);
    cleanup();

    const without = fakeServices();
    without.settleAll();
    renderPage(without.services);
    expect('repositoryCatalog' in (taskFeedProps.latest ?? {})).toBe(false);
  });

  it('wta_areq9_dashboard_renders_the_plugin_inbox_only_when_the_services_enable_it', () => {
    const off = fakeServices({
      pluginInbox: {
        enabled: () => false,
        inboxUrl: () => '/inbox',
        eventsUrl: () => '/events',
        tenant: () => undefined,
      },
    });
    off.settleAll();
    renderPage(off.services);
    expect(screen.queryByTestId('live-plugin-inbox')).toBeNull();
    cleanup();

    const on = fakeServices({
      pluginInbox: {
        enabled: () => true,
        inboxUrl: () => '/api/v1/plugin/inbox',
        eventsUrl: () => '/api/v1/plugin/events',
        tenant: () => 'tenant-1',
      },
    });
    on.settleAll();
    renderPage(on.services);
    expect(screen.queryByTestId('live-plugin-inbox')).not.toBeNull();
    expect(pluginProps.latest).toMatchObject({
      inboxUrl: '/api/v1/plugin/inbox',
      eventsUrl: '/api/v1/plugin/events',
      tenant: 'tenant-1',
    });
  });

  it('wta_areq9_dashboard_team_switcher_offers_the_teams_and_selects_through_the_services', () => {
    const select = vi.fn();
    const fake = fakeServices({
      teams: {
        allowAll: false,
        options: () => [
          { id: 'team-a', label: 'Org / Production' },
          { id: 'team-b', label: 'Org / Research' },
        ],
        active: () => 'team-a',
        select,
      },
    });
    fake.settleAll();
    renderPage(fake.services);
    expect(screen.getByTestId('team-switcher')).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'All teams' })).toBeNull();
    expect(screen.getAllByTestId('team-option')).toHaveLength(2);
    expect(screen.getByRole('button', { name: 'Org / Production' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    screen.getByRole('button', { name: 'Org / Research' }).click();
    expect(select).toHaveBeenCalledWith('team-b');
  });

  it('wta_areq9_dashboard_team_switcher_can_offer_all_teams_and_hides_with_no_teams', () => {
    const select = vi.fn();
    const withAll = fakeServices({
      teams: {
        allowAll: true,
        options: () => [{ id: 'team-a', label: 'Org / Production' }],
        active: () => undefined,
        select,
      },
    });
    withAll.settleAll();
    renderPage(withAll.services);
    expect(screen.getAllByTestId('team-option')).toHaveLength(2);
    expect(screen.getByRole('button', { name: 'All teams' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    screen.getByRole('button', { name: 'All teams' }).click();
    expect(select).toHaveBeenCalledWith(undefined);
    cleanup();

    const none = fakeServices({
      teams: { allowAll: true, options: () => [], active: () => undefined, select },
    });
    none.settleAll();
    renderPage(none.services);
    expect(screen.queryByTestId('team-switcher')).toBeNull();
  });

  it('dashboard_uses_the_one_line_status_bar_of_the_home_and_task_pages', async () => {
    // TDP-AREQ21 (operator, 2026-11-21): the frame's footer takes the page's
    // bar, so /dashboard has the home page's one row: the bell and Next in
    // inbox, New conversation and All shortcuts, then the focused element's hints.
    const { services, settleAll } = fakeServices();
    settleAll();
    const history = createMemoryHistory();
    history.set({ value: '/dashboard' });
    render(() => (
      <MetaProvider>
        <StorybookProviders>
          <FakeInboxProvider>
            <MemoryRouter history={history}>
              <Route
                path="/dashboard"
                component={() => (
                  <AppFrame>
                    <DashboardPageView vm={createDashboardPageVM(services)} />
                  </AppFrame>
                )}
              />
            </MemoryRouter>
          </FakeInboxProvider>
        </StorybookProviders>
      </MetaProvider>
    ));
    const footer = await screen.findByTestId('app-footer');
    const bar = await screen.findByTestId('dashboard-status-bar');
    expect(footer.contains(bar)).toBe(true);
    expect(footer.hasAttribute('data-page-bar')).toBe(true);
    const left = screen.getByTestId('app-footer-left');
    for (const id of [
      'input-required-trigger',
      'inbox-next',
      'shortcut-new-conversation',
      'shortcut-all-shortcuts',
    ])
      expect(left.contains(screen.getByTestId(id)), id).toBe(true);
    expect(
      screen.getByTestId('app-footer-right').contains(screen.getByTestId('app-footer-context')),
    ).toBe(true);
    // One row: the page draws no second bar of its own.
    expect(screen.getAllByRole('contentinfo')).toHaveLength(1);
  });
});
