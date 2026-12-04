/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WINBOX-AREQ1 (specs/WebUI-PRD.md): the bell's list leads to the inbox page.
 * "Show all" beside the list's heading is a link to `/inbox` in the page's
 * scope; following it closes the list and the router shows the page.
 *
 * The real `InboxProvider` and `StatusBarInbox` run inside a real router.
 * Mocks, and why: the REST client's inbox read (no server here).
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { InboxProvider } from '../../../contexts/InboxContext';
import { StatusBarInbox } from '../InboxNavigation';

vi.mock('../../../lib/api', () => ({
  apiClient: {
    getInbox: async () => ({
      generatedAt: new Date().toISOString(),
      items: [
        {
          id: 'sess-1@1',
          kind: 'blocked_question',
          session: { id: 'sess-1', agent: 'Claude', status: 'running', label: 'Fix the build' },
          priority: 'normal',
          effectivePriority: 'normal',
          position: 1,
          explanation: 'normal priority',
          enteredAt: new Date().toISOString(),
        },
      ],
    }),
  },
}));

afterEach(cleanup);

describe('the bell list leads to the inbox page (WINBOX-AREQ1)', () => {
  it('winbox_areq1_show_all_opens_the_inbox_page_and_closes_the_list', async () => {
    const history = createMemoryHistory();
    history.set({ value: '/tasks/sess-0' });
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
    await waitFor(() =>
      expect(screen.getByTestId('input-required-trigger').textContent).toMatch(/1/),
    );
    fireEvent.click(screen.getByTestId('input-required-trigger'));
    const link = await screen.findByTestId('inbox-list-show-all');
    expect(link.getAttribute('href')).toBe('/inbox');
    fireEvent.click(link);
    await waitFor(() => expect(history.get()).toBe('/inbox'));
    expect(screen.queryByTestId('inbox-list')).toBeNull();
  });
});
