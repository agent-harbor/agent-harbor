/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Instant Next (specs/Inbox-Prioritization.md § Navigation): Next and Prev are
 * route changes, and "reload and the browser's Back still open the same
 * item". The operator's place in the inbox (the item on screen and the items
 * Prev walks back through) survives a reload: the page that loads after it
 * restores the place the previous page saved. A reload must change neither
 * the item on screen nor where Prev goes, however the operator got there,
 * the browser's Back included.
 *
 * The real `InboxProvider` runs inside a real router, and a reload is the
 * provider unmounted and a new one mounted at the same URL, as a page load
 * builds it, with the same `sessionStorage`. Mocks, and why: the REST client's
 * inbox read (no server here; it answers a fixed order of three items).
 *
 * @tag inbox-prioritization
 * @spec specs/Inbox-Prioritization.md#navigation-prev-and-next-beside-the-bell
 */

import { cleanup, render, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory, useNavigate } from '@solidjs/router';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { InboxProvider, useInbox, type InboxContextValue } from '../InboxContext';

vi.mock('../../lib/api', () => ({
  apiClient: {
    getInbox: async () => ({
      generatedAt: new Date().toISOString(),
      items: ['sess-a', 'sess-b', 'sess-c'].map((id, index) => ({
        id: `${id}@1`,
        kind: 'ended_turn',
        session: { id, agent: 'Claude', status: 'running' },
        priority: 'normal',
        effectivePriority: 'normal',
        position: index + 1,
        explanation: 'normal priority',
        enteredAt: new Date(Date.now() - 60_000).toISOString(),
      })),
    }),
  },
}));

afterEach(() => {
  cleanup();
  window.sessionStorage.clear();
});

interface Page {
  inbox: InboxContextValue;
  /** Moves the route, as the router does for a link or the browser's Back. */
  goTo: (path: string) => void;
  path: () => string;
}

/** One page load at `path`: the provider in its router, the page reporting its item. */
async function loadPage(path: string, item: string): Promise<Page> {
  const history = createMemoryHistory();
  history.set({ value: path });
  let inbox: InboxContextValue | undefined;
  let goTo: (path: string) => void = () => undefined;
  function Capture() {
    inbox = useInbox();
    goTo = useNavigate();
    return <div data-testid="route" />;
  }
  render(() => (
    <MemoryRouter history={history}>
      <Route
        path="*"
        component={() => (
          <InboxProvider>
            <Capture />
          </InboxProvider>
        )}
      />
    </MemoryRouter>
  ));
  await waitFor(() => expect(inbox?.items().length).toBe(3));
  inbox!.show(item);
  return { inbox: inbox!, goTo, path: () => history.get() };
}

/** Next or Prev, then the route reaching the item and its page reporting it. */
async function press(page: Page, button: 'next' | 'prev'): Promise<string> {
  page.inbox[button]();
  const target = page.inbox.openingSessionId();
  expect(target).not.toBeNull();
  await waitFor(() => expect(page.path()).toContain(target!));
  page.inbox.show(target!);
  return target!;
}

/** The browser's Back to `item`: the route moves, the page reports its item. */
async function back(page: Page, item: string): Promise<void> {
  page.goTo(`/tasks/${item}`);
  await waitFor(() => expect(page.path()).toContain(item));
  page.inbox.show(item);
}

describe('InboxProvider: the place survives a reload', () => {
  it('a reload after Next keeps the item on screen and where Prev goes', async () => {
    const page = await loadPage('/tasks/sess-a', 'sess-a');
    await press(page, 'next');
    const live = { on: page.inbox.current()?.session?.id, prev: page.inbox.prevSessionId() };
    cleanup();
    const reloaded = await loadPage(page.path(), live.on!);
    expect(reloaded.inbox.current()?.session?.id).toBe(live.on);
    expect(reloaded.inbox.prevSessionId()).toBe(live.prev);
  });

  it("a reload after the browser's Back keeps the item on screen and where Prev goes", async () => {
    // The same walk twice from a fresh tab: once read without a reload, once
    // read after one. Walking Prev saves the place as it goes, so the two
    // reads cannot share one walk.
    const walk = async (): Promise<Page> => {
      const page = await loadPage('/tasks/sess-a', 'sess-a');
      const first = await press(page, 'next');
      const second = await press(page, 'next');
      expect([first, second]).toEqual(['sess-b', 'sess-a']);
      // The browser's Back, twice: to b, then to a. Neither is a press of
      // Prev, so the place changes without `go()`.
      await back(page, 'sess-b');
      await back(page, 'sess-a');
      return page;
    };
    const live = await walk();
    const on = live.inbox.current()?.session?.id;
    const livePrevs = await prevChain(live);
    cleanup();
    window.sessionStorage.clear();

    const before = await walk();
    const path = before.path();
    cleanup();
    const reloaded = await loadPage(path, on!);
    expect(reloaded.inbox.current()?.session?.id).toBe(on);
    expect(await prevChain(reloaded)).toEqual(livePrevs);
  });
});

/** Every item Prev opens, pressed until it has nowhere to go. */
async function prevChain(page: Page): Promise<string[]> {
  const chain: string[] = [];
  while (page.inbox.canPrev() && chain.length < 10) {
    chain.push(await press(page, 'prev'));
  }
  return chain;
}
