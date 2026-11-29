/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The operator's crash on the live hub (2026-11-06): after signing in, Next in
 * the inbox ended in the app's error boundary with "Stale read from <Show>."
 * (SolidJS throws it when a non-keyed `<Show>` child reads its accessor after
 * the condition went false). This drives the production route through the real
 * router (navigation is a transition) with the sequences that swap, drop and
 * rebuild warm pages: rapid Next, Prev, an item that disappears between the
 * preload and the click, and a first load straight into an opening item. Any
 * error thrown while rendering is caught by a boundary around the route and
 * fails the test with its message.
 *
 * Mocks: the services (fixtures), the router (memory) and a stub inbox whose
 * answers the test moves by hand (its real navigator is covered by
 * inbox-vm.test.ts). The pages are real.
 */

import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory, useNavigate, useParams } from '@solidjs/router';
import { ErrorBoundary, createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { InboxContext, type InboxContextValue } from '../../contexts/InboxContext';
import TaskDetailsRoute from '../../routes/(app)/tasks/[id]';
import { StorybookProviders } from '../../stories/MockProviders';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
} from '../../stand-ins/task-details';
import { TaskDetailsServicesProvider } from '../task-details/services-context';

afterEach(() => cleanup());

const ids = Array.from({ length: 12 }, (_, index) => `item-${index}`);

/** Renders the route; the returned controls move the inbox and the router like the real ones. */
async function mount(
  startAt: string,
  failures?: 'once' | 'always',
  details: 'loaded' | 'never' = 'loaded',
) {
  const fixture = defaultTaskDetailsFixture();
  const base = createMockTaskDetailsServices(fixture, []);
  let thrown = 0;
  // The session's details never arrive: every REST read stays pending, as on a slow hub.
  if (details === 'never') {
    for (const key of Object.keys(base.api) as Array<keyof typeof base.api>) {
      if (typeof base.api[key] === 'function') {
        (base.api as unknown as Record<string, unknown>)[key] = () => new Promise(() => undefined);
      }
    }
  }
  // A page whose data layer throws while it renders (the operator's crash, whatever its cause).
  const list = base.sidebar.history.list;
  const services: typeof base = failures
    ? {
        ...base,
        sidebar: {
          ...base.sidebar,
          history: {
            ...base.sidebar.history,
            list: {
              ...list,
              refresh: (...args: Parameters<typeof list.refresh>) => {
                if (failures === 'always' || thrown < 1) {
                  thrown += 1;
                  throw new Error('Stale read from <Show>.');
                }
                return list.refresh(...args);
              },
            },
          },
        },
      }
    : base;
  const errors: string[] = [];
  const onError = (event: ErrorEvent) => errors.push(event.message);
  window.addEventListener('error', onError);

  const [next, setNext] = createSignal<string | null>(null);
  const [prev, setPrev] = createSignal<string | null>(null);
  const [opening, setOpening] = createSignal<string | null>(null);
  let go: (path: string) => void = () => undefined;
  const inbox = {
    items: () => [],
    current: () => null,
    degraded: () => [],
    itemFor: () => null,
    position: () => null,
    arrivedByNavigation: () => false,
    canNext: () => true,
    canPrev: () => true,
    next: () => undefined,
    prev: () => undefined,
    open: () => undefined,
    show: () => undefined,
    serverNow: () => Date.now(),
    setPriority: async (_id: string, priority: unknown) => priority,
    refresh: () => undefined,
    readStatus: () => ({ state: 'current' }),
    loaded: () => true,
    completeness: () => ({ backfill: null, unknown: 0 }),
    localNow: () => Date.now(),
    budgetItemFor: () => null,
    approveBudget: async () => {
      throw new Error('no budget approval in this test');
    },
    nextSessionId: next,
    prevSessionId: prev,
    openingSessionId: opening,
  } as unknown as InboxContextValue;

  const history = createMemoryHistory();
  history.set({ value: startAt });
  render(() => (
    <StorybookProviders>
      <InboxContext.Provider value={inbox}>
        <MemoryRouter history={history}>
          <Route
            path="*"
            component={() => {
              go = useNavigate();
              return <div data-testid="elsewhere" />;
            }}
          />
          <Route
            path="/tasks/:id"
            component={() => {
              go = useNavigate();
              const params = useParams();
              return (
                <ErrorBoundary
                  fallback={error => {
                    errors.push(String((error as Error)?.message ?? error));
                    return <div data-testid="boundary">{String(error)}</div>;
                  }}
                >
                  <TaskDetailsServicesProvider
                    services={{
                      ...services,
                      router: { ...services.router, routeId: () => params['id'] },
                    }}
                  >
                    <TaskDetailsRoute />
                  </TaskDetailsServicesProvider>
                </ErrorBoundary>
              );
            }}
          />
        </MemoryRouter>
      </InboxContext.Provider>
    </StorybookProviders>
  ));

  /** What the inbox does on Next: names the item it opens, moves the neighbours, then the route follows. */
  const pressNext = (to: string, newNext: string | null, from: string) => {
    setOpening(to);
    setPrev(from);
    setNext(newNext);
    go(`/tasks/${to}`);
  };
  const pressPrev = (to: string, newPrev: string | null, from: string) => {
    setOpening(to);
    setNext(from);
    setPrev(newPrev);
    go(`/tasks/${to}`);
  };
  return {
    errors,
    setNext,
    setPrev,
    setOpening,
    pressNext,
    pressPrev,
    go: (path: string) => go(path),
    done: () => window.removeEventListener('error', onError),
  };
}

const settle = () => new Promise(resolve => setTimeout(resolve, 30));

/**
 * Waits until a swap has settled, on the condition itself rather than a fixed delay: the
 * page on screen is `shown`'s, exactly `mounted` are kept, and every kept page has loaded its
 * activity (the fixture's recorded run), which the page newly kept warm does in the
 * macrotasks after the swap. Stops early if the route's boundary caught an error; the
 * caller asserts there was none.
 */
async function settled(shown: string, mounted: readonly string[]) {
  await waitFor(
    () => {
      if (screen.queryByTestId('boundary')) return;
      const items = screen.getAllByTestId('warm-item');
      const visible = items.filter(element => element.getAttribute('aria-hidden') !== 'true');
      expect(visible.map(element => element.getAttribute('data-session-id'))).toEqual([shown]);
      expect(items.map(element => element.getAttribute('data-session-id')).sort()).toEqual(
        [...mounted].sort(),
      );
      for (const element of items)
        expect(
          element.querySelector('[data-testid="task-details-activity-panel"]')?.textContent,
        ).toContain('data validation module');
    },
    // A swap builds a page; on a loaded machine that alone can take several seconds.
    { timeout: SWAP_TIMEOUT_MS },
  );
}

// The page renders a recorded run (WTA-AREQ13), heavier in jsdom than the
// hand-written events it replaced.
vi.setConfig({ testTimeout: 30_000 });

// Next and Prev back and forth: 13 swaps, each building a page and loading its recorded run.
// Measured: ~10-12 s alone; 10-45 s (median 21 s) over 20 runs with the full suite running
// in parallel on the same machine (32 cores). The budget leaves ~2.7x headroom over the
// worst loaded run; a swap took ~3.5 s on average in that run.
const BACK_AND_FORTH_TIMEOUT_MS = 120_000;
const SWAP_TIMEOUT_MS = 30_000;

describe('task details: swapping warm pages never throws', () => {
  it('tdp_areq1_rapid_next_through_a_dozen_items_never_reaches_the_error_boundary', async () => {
    const page = await mount(`/tasks/${ids[0]}`);
    page.setNext(ids[1]!);
    await waitFor(() => expect(screen.getAllByTestId('warm-item').length).toBeGreaterThan(0));
    for (let index = 1; index < ids.length; index += 1) {
      page.pressNext(ids[index]!, ids[index + 1] ?? null, ids[index - 1]!);
      // Rapid: only a microtask between presses, as a held key does.
      await Promise.resolve();
    }
    await settle();
    expect(page.errors).toEqual([]);
    expect(screen.queryByTestId('boundary')).toBeNull();
    page.done();
  });

  it(
    'tdp_areq1_next_and_prev_back_and_forth_never_reaches_the_error_boundary',
    async () => {
      const page = await mount(`/tasks/${ids[3]}`);
      page.setNext(ids[4]!);
      page.setPrev(ids[2]!);
      await settled(ids[3]!, [ids[2]!, ids[3]!, ids[4]!]);
      const unharmed = (step: string) => {
        expect(page.errors, step).toEqual([]);
        expect(screen.queryByTestId('boundary'), step).toBeNull();
        expect(screen.queryByTestId('task-details-page-failed'), step).toBeNull();
      };
      unharmed('opened');
      for (let round = 0; round < 6; round += 1) {
        page.pressNext(ids[4]!, ids[5]!, ids[3]!);
        await settled(ids[4]!, [ids[3]!, ids[4]!, ids[5]!]);
        unharmed(`Next, round ${round}`);
        page.pressPrev(ids[3]!, ids[2]!, ids[4]!);
        await settled(ids[3]!, [ids[2]!, ids[3]!, ids[4]!]);
        unharmed(`Prev, round ${round}`);
      }
      page.done();
    },
    BACK_AND_FORTH_TIMEOUT_MS,
  );

  it('tdp_areq1_an_item_that_disappears_between_the_preload_and_the_click_is_survived', async () => {
    const page = await mount(`/tasks/${ids[0]}`);
    page.setNext(ids[1]!);
    await settle();
    // The warm item leaves the inbox (answered elsewhere), then the click goes to what is now next.
    page.setNext(null);
    await settle();
    page.pressNext(ids[2]!, ids[3]!, ids[0]!);
    await settle();
    page.setNext(null);
    page.setPrev(null);
    await settle();
    expect(page.errors).toEqual([]);
    expect(screen.queryByTestId('boundary')).toBeNull();
    page.done();
  });

  it('tdp_areq1_next_pressed_on_the_dashboard_opens_the_task_page_cold_without_throwing', async () => {
    const page = await mount('/');
    // The route that stands for the dashboard is a plain element; Next opens the first item.
    page.setOpening(ids[0]!);
    page.setNext(ids[1]!);
    page.go(`/tasks/${ids[0]}`);
    await waitFor(() => expect(screen.getAllByTestId('warm-item').length).toBeGreaterThan(0));
    await settle();
    // Straight on: the user presses Next again while the first page is still loading.
    page.pressNext(ids[1]!, ids[2]!, ids[0]!);
    await settle();
    expect(page.errors).toEqual([]);
    expect(screen.queryByTestId('boundary')).toBeNull();
    page.done();
  });

  it('tdp_areq1_a_page_that_throws_once_is_built_again_and_never_reaches_the_app_boundary', async () => {
    const page = await mount(`/tasks/${ids[0]}`, 'once');
    await waitFor(() => expect(screen.getAllByTestId('task-details').length).toBeGreaterThan(0));
    expect(screen.queryByTestId('boundary')).toBeNull();
    expect(screen.queryByTestId('task-details-page-failed')).toBeNull();
    page.done();
  });

  it('tdp_areq1_a_page_that_keeps_throwing_shows_its_own_retry_not_the_app_boundary', async () => {
    const page = await mount(`/tasks/${ids[0]}`, 'always');
    await waitFor(() => expect(screen.getByTestId('task-details-page-failed')).toBeTruthy());
    expect(screen.getByTestId('task-details-page-retry')).toBeTruthy();
    expect(screen.queryByTestId('boundary')).toBeNull();
    page.done();
  });

  it('tdp_areq1_next_from_the_home_page_with_session_details_that_have_not_loaded_reads_nothing_undefined', async () => {
    const page = await mount('/', undefined, 'never');
    page.setOpening(ids[0]!);
    page.setNext(ids[1]!);
    page.go(`/tasks/${ids[0]}`);
    await waitFor(() => expect(screen.getAllByTestId('warm-item').length).toBeGreaterThan(0));
    await settle();
    await settle();
    expect(page.errors).toEqual([]);
    expect(screen.queryByTestId('boundary')).toBeNull();
    expect(screen.queryByTestId('task-details-page-failed')).toBeNull();
    page.done();
  });
});
