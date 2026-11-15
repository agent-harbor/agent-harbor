/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ9 and WTA-AREQ5 (specs/WebUI-Testing-Architecture.md), slice 2: the
 * production dashboard View and the real task feed render from the fake services
 * and fixture contexts alone. "StoryBook is supposed to mock only services used
 * by the ViewModels" (operator, 2026-11-05): the dashboard's services are its
 * reads (`DashboardServices`) and the app-wide session and draft state the feed
 * reads (the contexts), and the fixture feeds both.
 *
 * Mocks: none beyond those services, the memory router the feed's navigation
 * needs, and a failing `fetch`, which proves nothing reaches the network.
 */

import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import { MemoryRouter, Route, createAsync, createMemoryHistory } from '@solidjs/router';
import { Suspense } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { StorybookProviders } from '../../stories/MockProviders';
import {
  createMockDashboardServices,
  defaultDashboardFixture,
} from '../../stories/pages/dashboard-mock-services';
import { createDashboardPageVM } from '../dashboard/dashboard-page-vm';
import { DashboardPageView } from '../dashboard/DashboardPageView';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function renderDashboard(fixture = defaultDashboardFixture()) {
  const history = createMemoryHistory();
  history.set({ value: '/' });
  render(() => (
    <MetaProvider>
      <StorybookProviders sessions={fixture.sessions} drafts={fixture.drafts}>
        <MemoryRouter history={history}>
          <Route
            path="/"
            component={() => (
              <DashboardPageView vm={createDashboardPageVM(createMockDashboardServices(fixture))} />
            )}
          />
        </MemoryRouter>
      </StorybookProviders>
    </MetaProvider>
  ));
  return fixture;
}

describe('the production dashboard over fake services', () => {
  it('wta_areq9_the_production_dashboard_renders_the_fixture_from_fake_services_alone', async () => {
    const fetchSpy = vi.fn((...args: unknown[]) =>
      Promise.reject(new Error('the dashboard reached the network: ' + String(args[0]))),
    );
    vi.stubGlobal('fetch', fetchSpy);
    const fixture = renderDashboard();

    await waitFor(() => expect(screen.queryByTestId('task-feed')).not.toBeNull());
    // The fixture's sessions are on the page: the feed read them from the fixture contexts.
    for (const session of fixture.sessions) {
      expect(document.body.textContent, session.prompt).toContain(session.prompt);
    }
    // ...and so is its draft.
    expect(screen.queryAllByTestId('draft-task-card').length).toBeGreaterThan(0);
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it('wta_areq9_the_feed_follows_its_sessions_through_the_services_events_not_an_event_source', async () => {
    // jsdom has no EventSource: a card that opened one itself would throw. The
    // running session subscribes through the services, which here are a spy.
    const subscribed: string[] = [];
    const fixture = {
      ...defaultDashboardFixture(),
      events: (sessionId: string) => {
        subscribed.push(sessionId);
        return () => undefined;
      },
    };
    renderDashboard(fixture);
    await waitFor(() => expect(screen.queryAllByTestId('task-card').length).toBeGreaterThan(0));
    await waitFor(() => expect(subscribed).toContain('session-1'));
  });

  it('wta_areq9_an_empty_fixture_renders_the_feed_with_no_sessions', async () => {
    renderDashboard({ ...defaultDashboardFixture(), sessions: [], drafts: [] });
    await waitFor(() => expect(screen.queryByTestId('task-feed')).not.toBeNull());
    expect(screen.queryAllByTestId('task-card')).toHaveLength(0);
  });
});

describe('the dashboard while its task list is still loading', () => {
  it('a_slow_task_read_leaves_the_page_painted_with_the_dashboards_own_loading_state', async () => {
    // The real routes sit under a root <Suspense> with no fallback (app.tsx). A
    // read that suspends past the dashboard's own boundary blanks the whole page
    // (header included) until the slowest read settles: five seconds on m1.
    const fixture = defaultDashboardFixture();
    const services = createMockDashboardServices(fixture);
    let settle: (value: typeof fixture.tasks) => void = () => undefined;
    const slow = new Promise<typeof fixture.tasks>(resolve => {
      settle = resolve;
    });
    const history = createMemoryHistory();
    history.set({ value: '/' });
    render(() => (
      <MetaProvider>
        <StorybookProviders sessions={fixture.sessions} drafts={fixture.drafts}>
          <MemoryRouter
            history={history}
            root={props => (
              <Suspense fallback={<div data-testid="root-blank" />}>
                <header data-testid="shell-header">shell</header>
                {props.children}
              </Suspense>
            )}
          >
            <Route
              path="/"
              component={() => {
                const tasks = createAsync(() => slow);
                return (
                  <DashboardPageView
                    vm={createDashboardPageVM({
                      ...services,
                      data: { ...services.data, tasks },
                    })}
                  />
                );
              }}
            />
          </MemoryRouter>
        </StorybookProviders>
      </MetaProvider>
    ));

    await waitFor(() => expect(screen.queryByTestId('dashboard-loading')).not.toBeNull());
    expect(screen.queryByTestId('root-blank')).toBeNull();
    settle(fixture.tasks);
    await waitFor(() => expect(screen.queryByTestId('task-feed')).not.toBeNull());
    expect(screen.queryByTestId('dashboard-loading')).toBeNull();
  });
});
