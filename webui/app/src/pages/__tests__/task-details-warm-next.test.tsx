/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ1 (specs/WebUI-Task-Details-Page.md): "when I click the Next button,
 * this is an immediate change (just something in the DOM gets hidden and
 * another thing gets unhidden)" (operator, 2026-11-05).
 *
 * The production route is rendered over fake services with an inbox whose
 * selector names a next item. The test asserts that the next item's page is
 * already in the DOM, hidden and inert; that choosing Next makes no request
 * and builds no page, it only flips which wrapper is visible; and that a
 * warm page does nothing a person could notice: no window shortcuts, no
 * "seen" mark for the inbox.
 *
 * Mocks: the services (fixtures; counted so the click path can be proven free
 * of requests), the memory router, and a stub inbox context (its real
 * navigator is covered by inbox-vm.test.ts). The pages themselves are real.
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory, useParams } from '@solidjs/router';
import { Suspense, createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { createStandInWorkspaceSidebarServices } from '../../stand-ins/sidebar';
import { InboxContext, type InboxContextValue } from '../../contexts/InboxContext';
import TaskDetailsRoute from '../../routes/(app)/tasks/[id]';
import { StorybookProviders } from '../../stories/MockProviders';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
} from '../../stand-ins/task-details';
import { TaskDetailsServicesProvider } from '../task-details/services-context';
import type { TaskDetailsServices } from '../task-details/services';

afterEach(() => {
  cleanup();
  fixture = baseFixture;
});

const baseFixture = defaultTaskDetailsFixture();
let fixture = baseFixture;
const SHOWN = fixture.taskId;
const NEXT = 'task-next';

/** The services, with every REST call counted by method name. */
function countedServices(navigated: string[]): { services: TaskDetailsServices; calls: string[] } {
  const base = createMockTaskDetailsServices(fixture, navigated);
  const calls: string[] = [];
  const api = new Proxy(base.api, {
    get(target, property, receiver) {
      const value = Reflect.get(target, property, receiver) as unknown;
      if (typeof property !== 'string' || typeof value !== 'function') return value;
      return (...args: unknown[]) => {
        calls.push(property);
        return (value as (...a: unknown[]) => unknown)(...args);
      };
    },
  });
  return { services: { ...base, api }, calls };
}

function stubInbox(
  shows: string[],
  neighbours: {
    next: () => string | null;
    prev: () => string | null;
    opening: () => string | null;
  },
): InboxContextValue {
  return {
    items: () => [],
    current: () => null,
    degraded: () => [],
    completeness: () => ({ backfill: null, unknown: 0 }),
    itemFor: () => null,
    position: () => null,
    arrivedByNavigation: () => false,
    canNext: () => true,
    canPrev: () => false,
    next: () => undefined,
    prev: () => undefined,
    open: () => undefined,
    show: id => {
      shows.push(id);
    },
    serverNow: () => Date.now(),
    setPriority: async (_id, priority) => priority,
    refresh: () => undefined,
    budgetItemFor: () => null,
    approveBudget: async () => {
      throw new Error('no budget approval in this test');
    },
    readStatus: () => ({ state: 'current' }),
    loaded: () => true,
    localNow: () => Date.now(),
    nextSessionId: neighbours.next,
    openingSessionId: neighbours.opening,
    prevSessionId: neighbours.prev,
    // No search in this test (WINBOX-REQ4): every item walks.
    search: () => '',
    searchActive: () => false,
    setSearch: () => undefined,
    openSearch: () => undefined,
    clearSearch: () => undefined,
    matching: () => [],
  } as InboxContextValue;
}

async function renderRoute() {
  const navigated: string[] = [];
  const shows: string[] = [];
  const { services: counted, calls } = countedServices(navigated);
  // The sidebar's history list store is app-wide: record every READ it makes of the hub
  // (not every request for one: a fresh list is not read again).
  const listReads: Array<Record<string, unknown>> = [];
  // ...and every query any page asks it for, read or not (a fresh list is not read again).
  const listRequests: Array<Record<string, string>> = [];
  const sidebar = createStandInWorkspaceSidebarServices({
    readHistory: async params => {
      listReads.push({ ...params });
      return { ok: true, items: [] };
    },
  });
  const list = sidebar.history.list;
  const services: TaskDetailsServices = {
    ...counted,
    sidebar: {
      ...sidebar,
      history: {
        ...sidebar.history,
        list: {
          ...list,
          refresh: (params, options) => {
            listRequests.push({ ...params });
            return list.refresh(params, options);
          },
        },
      },
    },
  };
  const [nextId, setNextId] = createSignal<string | null>(NEXT);
  const [prevId, setPrevId] = createSignal<string | null>(null);
  const [openingId, setOpeningId] = createSignal<string | null>(null);
  // What the real inbox does when Next is pressed: it says it is opening the
  // item and moves its answers on, and the route follows.
  const pressNext = () => {
    setOpeningId(NEXT);
    setPrevId(SHOWN);
    setNextId(null);
  };
  const history = createMemoryHistory();
  history.set({ value: `/tasks/${SHOWN}` });
  render(() => (
    <StorybookProviders>
      <InboxContext.Provider
        value={stubInbox(shows, { next: nextId, prev: prevId, opening: openingId })}
      >
        <MemoryRouter history={history}>
          <Route
            path="/tasks/:id"
            component={() => {
              // The live services read the route id from the router; so does this one.
              const params = useParams();
              return (
                <TaskDetailsServicesProvider
                  services={{
                    ...services,
                    router: {
                      ...services.router,
                      routeId: () => params['id'],
                    },
                  }}
                >
                  <TaskDetailsRoute />
                </TaskDetailsServicesProvider>
              );
            }}
          />
        </MemoryRouter>
      </InboxContext.Provider>
    </StorybookProviders>
  ));
  await waitFor(() => expect(screen.getAllByTestId('warm-item')).toHaveLength(2));
  // Settled: both pages read what they need.
  await waitFor(() =>
    expect(screen.getAllByTestId('task-details-activity-panel')[0]?.textContent).toContain(
      'data validation module',
    ),
  );
  return { history, navigated, shows, calls, listReads, listRequests, pressNext };
}

const item = (id: string) =>
  screen.getAllByTestId('warm-item').find(el => el.getAttribute('data-session-id') === id)!;

// The page renders a recorded run (WTA-AREQ13), heavier in jsdom than the
// hand-written events it replaced.
vi.setConfig({ testTimeout: 30_000 });

describe('task details: the next item is warm', () => {
  it('tdp_areq1_the_next_page_is_in_the_dom_hidden_and_inert_while_the_shown_one_is_visible', async () => {
    await renderRoute();
    const shown = item(SHOWN);
    const warm = item(NEXT);
    expect(shown.hasAttribute('hidden')).toBe(false);
    expect(shown.hasAttribute('inert')).toBe(false);
    expect(warm.hasAttribute('hidden')).toBe(true);
    expect(warm.hasAttribute('inert')).toBe(true);
    expect(warm.getAttribute('aria-hidden')).toBe('true');
    // The warm page is a whole page, not a placeholder.
    expect(warm.querySelector('[data-testid="task-details"]')).not.toBeNull();
  });

  it('tdp_areq12_a_warm_page_never_rewrites_the_shared_sessions_list_query', async () => {
    const { listReads, listRequests } = await renderRoute();
    await waitFor(() => expect(listReads.length).toBeGreaterThan(0));
    const searchOf = (id: string) =>
      item(id).querySelector<HTMLInputElement>('[data-testid="left-sidebar"] input')!;
    // The warm page's own search is typed into first: were it to read, its query would reach
    // the shared store before the shown page's (both settle after the same debounce).
    fireEvent.input(searchOf(NEXT), { target: { value: 'warmquery' } });
    // The shown page's sidebar searches its history.
    fireEvent.input(searchOf(SHOWN), { target: { value: 'oauth' } });
    // The shown page's query lands (a debounce and a render: slow on a loaded machine).
    await waitFor(
      () => expect(listReads.at(-1)).toMatchObject({ q: expect.stringContaining('oauth') }),
      { timeout: 10_000 },
    );
    await new Promise(resolve => setTimeout(resolve, 50));
    // Across the whole sequence, no page asked the shared store for the warm page's query...
    expect(listRequests.length).toBeGreaterThan(0);
    for (const request of [...listRequests, ...listReads])
      expect(String(request['q'] ?? '')).not.toContain('warmquery');
    // ...and every request and read since the search is the shown page's query: the warm
    // page never put its own (empty) query back either.
    for (const log of [listRequests, listReads] as Array<Array<Record<string, unknown>>>) {
      const first = log.findIndex(entry => typeof entry['q'] === 'string');
      expect(first).toBeGreaterThanOrEqual(0);
      for (const entry of log.slice(first))
        expect(entry).toMatchObject({ q: expect.stringContaining('oauth') });
    }
  });

  it('plb_history_budget_pressing_next_makes_no_further_history_read', async () => {
    const { history, listReads, pressNext } = await renderRoute();
    await waitFor(() => expect(listReads.length).toBeGreaterThan(0));
    const before = listReads.length;
    pressNext();
    history.set({ value: `/tasks/${NEXT}` });
    await waitFor(() => expect(item(NEXT).hasAttribute('hidden')).toBe(false));
    await new Promise(resolve => setTimeout(resolve, 50));
    // The list was read when the first page opened; Next shows another page of the same list.
    expect(listReads.length).toBe(before);
  });

  it('tdp_areq1_choosing_next_only_flips_visibility_and_builds_and_requests_nothing', async () => {
    const { history, calls, pressNext } = await renderRoute();
    const warm = item(NEXT);
    const shownBefore = item(SHOWN);
    const callsBefore = calls.length;

    pressNext();
    history.set({ value: `/tasks/${NEXT}` });

    // The very same elements swap roles (no page was built).
    await waitFor(() => expect(warm.hasAttribute('hidden')).toBe(false));
    expect(item(NEXT)).toBe(warm);
    expect(item(SHOWN)).toBe(shownBefore);
    expect(warm.hasAttribute('hidden')).toBe(false);
    expect(warm.hasAttribute('inert')).toBe(false);
    expect(warm.getAttribute('aria-hidden')).toBeNull();
    expect(shownBefore.hasAttribute('hidden')).toBe(true);
    expect(shownBefore.hasAttribute('inert')).toBe(true);
    // ...and nothing was requested on the click path.
    expect(calls.length).toBe(callsBefore);
    // The page that was left stays warm: it is the new Prev.
    expect(screen.getAllByTestId('warm-item').length).toBeGreaterThanOrEqual(2);
  });

  it('wpar_areq1_only_the_shown_page_holds_a_usage_summary_stream', async () => {
    // A browser keeps six connections per origin over HTTP/1.1 (WDASH-AREQ1, "Live activity"):
    // the warm pages must not each hold a usage-summary stream.
    const open: string[] = [];
    const base = createMockTaskDetailsServices(fixture);
    const stubbed: TaskDetailsServices = {
      ...base,
      statusChips: {
        ...base.statusChips,
        openStream: (sessionId, handlers) => {
          open.push(sessionId);
          const close = base.statusChips.openStream(sessionId, handlers);
          return () => {
            open.splice(open.indexOf(sessionId), 1);
            close();
          };
        },
      },
    };
    const history = createMemoryHistory();
    history.set({ value: `/tasks/${SHOWN}` });
    render(() => (
      <StorybookProviders>
        <InboxContext.Provider
          value={stubInbox([], { next: () => NEXT, prev: () => null, opening: () => null })}
        >
          <MemoryRouter history={history}>
            <Route
              path="/tasks/:id"
              component={() => {
                const params = useParams();
                return (
                  <TaskDetailsServicesProvider
                    services={{
                      ...stubbed,
                      router: { ...stubbed.router, routeId: () => params['id'] },
                    }}
                  >
                    <TaskDetailsRoute />
                  </TaskDetailsServicesProvider>
                );
              }}
            />
          </MemoryRouter>
        </InboxContext.Provider>
      </StorybookProviders>
    ));
    await waitFor(() => expect(screen.getAllByTestId('warm-item')).toHaveLength(2));
    await waitFor(() => expect(open).toHaveLength(1));
    await new Promise(resolve => setTimeout(resolve, 100));
    expect(open).toHaveLength(1);
    history.set({ value: `/tasks/${NEXT}` });
    await waitFor(() => expect(item(NEXT).hasAttribute('hidden')).toBe(false));
    // Showing the next page moves the stream: still exactly one is open.
    await waitFor(() => expect(open).toHaveLength(1));
    await new Promise(resolve => setTimeout(resolve, 100));
    expect(open).toHaveLength(1);
  });

  it('tdp_areq1_a_warm_page_binds_no_window_shortcuts', async () => {
    const { navigated } = await renderRoute();
    // Esc leaves the task page: once, by the shown page, not once per page.
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    expect(navigated).toEqual(['/']);
  });

  it('tdp_areq1_a_warm_page_records_no_seen_mark_only_the_shown_page_does', async () => {
    const { history, shows } = await renderRoute();
    // One mark, though two pages are mounted (the fake answers every id with one session).
    expect(shows).toHaveLength(1);
    history.set({ value: `/tasks/${NEXT}` });
    await waitFor(() => expect(shows).toHaveLength(2));
  });

  it('tdp_areq1_a_warm_page_has_its_terminal_attached_so_the_switch_finds_it_live', async () => {
    // The viewer's remembered view is the terminal, so every page opens on it.
    fixture = { ...baseFixture, centerView: 'terminal' };
    const { history, pressNext } = await renderRoute();
    // Both pages mounted their terminal: the warm one is already following.
    await waitFor(() => expect(screen.queryAllByTestId('center-view-terminal')).toHaveLength(2));
    const warmTerminal = item(NEXT).querySelector('[data-testid="center-view-terminal"]')!;
    pressNext();
    history.set({ value: `/tasks/${NEXT}` });
    await waitFor(() => expect(item(NEXT).hasAttribute('hidden')).toBe(false));
    // Showing it kept the very same terminal element: nothing was rebuilt.
    expect(item(NEXT).querySelector('[data-testid="center-view-terminal"]')).toBe(warmTerminal);
  });

  it('tdp_areq1_a_page_far_from_the_inbox_is_not_kept_after_the_operator_leaves_it', async () => {
    const { history } = await renderRoute();
    history.set({ value: '/tasks/elsewhere' });
    await waitFor(() => expect(screen.queryByTestId('task-details')).not.toBeNull());
    const ids = screen.getAllByTestId('warm-item').map(el => el.getAttribute('data-session-id'));
    expect(ids).not.toContain(SHOWN);
    expect(ids).toContain('elsewhere');
    expect(ids).toContain(NEXT);
    vi.restoreAllMocks();
  });
});

describe('task details: a page that is still loading never blanks the app', () => {
  it('tdp_areq1_a_loading_page_suspends_its_own_boundary_not_the_apps_root', async () => {
    // The app root is `<Suspense>{children}</Suspense>` with no fallback (app.tsx):
    // a resource that registers with it removes the whole app from the screen
    // until it settles. Each page's resources must register with that page's own
    // boundary instead, so a page that is loading shows its own loading view and
    // every other page stays on screen. Found by the real-browser check of Next:
    // the whole body was empty for a moment after the click.
    const base = createMockTaskDetailsServices(fixture);
    const api = new Proxy(base.api, {
      get(target, property, receiver) {
        if (property === 'getSession') {
          // A read that has not answered yet: the page is loading.
          return () => new Promise(() => undefined);
        }
        return Reflect.get(target, property, receiver);
      },
    });
    const history = createMemoryHistory();
    history.set({ value: `/tasks/${SHOWN}` });
    render(() => (
      <StorybookProviders>
        <Suspense fallback={<div data-testid="root-fallback" />}>
          <TaskDetailsServicesProvider services={{ ...base, api }}>
            <MemoryRouter history={history}>
              <Route
                path="/tasks/:id"
                component={() => {
                  const params = useParams();
                  return (
                    <TaskDetailsServicesProvider
                      services={{
                        ...base,
                        api,
                        router: { ...base.router, routeId: () => params['id'] },
                      }}
                    >
                      <TaskDetailsRoute />
                    </TaskDetailsServicesProvider>
                  );
                }}
              />
            </MemoryRouter>
          </TaskDetailsServicesProvider>
        </Suspense>
      </StorybookProviders>
    ));
    await new Promise(resolve => setTimeout(resolve, 400));
    expect(screen.queryByTestId('root-fallback'), 'the app root did not suspend').toBeNull();
    expect(
      screen.queryByTestId('task-details-loading'),
      "the page's own loading view",
    ).not.toBeNull();
  });
});
