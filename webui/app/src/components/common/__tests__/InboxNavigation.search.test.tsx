/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WINBOX-REQ4 (specs/WebUI-PRD.md) in the bell's list: a tag pill opens the
 * inbox page on its search with the first match focused (INBP-17), the list
 * then shows the active search with **Clear search**, and Clear search on the
 * inbox page also drops `?q=`, so the page shows every card again.
 *
 * The real `InboxProvider` and `StatusBarInbox` run inside a real router.
 * Mocks, and why: the REST client's inbox read (no server here).
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { InboxProvider } from '../../../contexts/InboxContext';
import { StatusBarInbox } from '../InboxNavigation';

const item = (n: number, tags: string[]) => ({
  id: `sess-${n}@1`,
  kind: 'blocked_question',
  session: { id: `sess-${n}`, agent: 'Claude', status: 'running', label: `Session ${n}` },
  priority: 'normal',
  effectivePriority: 'normal',
  position: n,
  explanation: 'normal priority',
  enteredAt: new Date().toISOString(),
  tags,
});

vi.mock('../../../lib/api', () => ({
  apiClient: {
    getInbox: async () => ({
      generatedAt: new Date().toISOString(),
      // sess-1 does not carry `bios`; sess-2 and sess-3 do, sess-2 first.
      items: [item(1, ['other']), item(2, ['bios']), item(3, ['BIOS'])],
    }),
  },
}));

afterEach(cleanup);

function mount(at: string) {
  const history = createMemoryHistory();
  history.set({ value: at });
  render(() => (
    <MemoryRouter history={history}>
      <Route
        path="*"
        component={() => (
          <InboxProvider>
            <StatusBarInbox />
          </InboxProvider>
        )}
      />
    </MemoryRouter>
  ));
  return history;
}

const openList = async () => {
  await waitFor(() =>
    expect(screen.getByTestId('input-required-trigger').textContent).toMatch(/3/),
  );
  fireEvent.click(screen.getByTestId('input-required-trigger'));
  return screen.findByTestId('inbox-list');
};

describe('the bell list searches by tag or session (WINBOX-REQ4)', () => {
  it('winbox_req4_a_bell_pill_opens_the_inbox_page_on_its_first_match', async () => {
    const history = mount('/tasks/sess-0');
    const list = await openList();
    // The pill sits in sess-3's row; its search's first match is sess-2.
    const bios = within(list)
      .getAllByTestId('inbox-tag-pill')
      .find(pill => pill.textContent === '#BIOS')!;
    fireEvent.click(bios);
    await waitFor(() => {
      const url = new URL(history.get(), 'http://test.local');
      expect(url.pathname).toBe('/inbox');
      expect(url.searchParams.get('q')).toBe('tag:BIOS');
      expect(url.searchParams.get('item')).toBe('sess-2');
    });
    expect(screen.queryByTestId('inbox-list')).toBeNull();
  });

  it('winbox_req4_bell_clear_search_on_the_inbox_page_drops_q', async () => {
    const history = mount('/inbox?item=sess-2&q=tag%3Abios');
    const list = await openList();
    const line = await within(list).findByTestId('inbox-list-search');
    expect(line.textContent).toContain('2 matching tag:bios');
    fireEvent.click(within(list).getByTestId('inbox-list-clear-search'));
    await waitFor(() => expect(history.get()).toBe('/inbox?item=sess-2'));
    await waitFor(() => expect(screen.queryByTestId('inbox-list-search')).toBeNull());
  });

  it('winbox_req4_bell_clear_search_elsewhere_leaves_the_url', async () => {
    const history = mount('/tasks/sess-0');
    const list = await openList();
    const pill = within(list)
      .getAllByTestId('inbox-tag-pill')
      .find(p => p.textContent === '#other')!;
    fireEvent.click(pill);
    await waitFor(() => expect(new URL(history.get(), 'http://t').pathname).toBe('/inbox'));
    history.set({ value: '/tasks/sess-0' });
    await waitFor(() => expect(history.get()).toBe('/tasks/sess-0'));
    const again = await openList();
    fireEvent.click(await within(again).findByTestId('inbox-list-clear-search'));
    await waitFor(() => expect(screen.queryByTestId('inbox-list-search')).toBeNull());
    expect(history.get()).toBe('/tasks/sess-0');
  });
});
