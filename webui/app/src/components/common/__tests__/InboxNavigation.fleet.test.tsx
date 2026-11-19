/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DAPP-AREQ3 item 3 (specs/Agent-Harbor-GUI.md): the desktop app's inbox is
 * the local daemon's, which merges each connected hub's items (tagged with
 * `server`) and lists a hub it could not read under `degraded`. The bell's
 * dropdown names a hub item's server, and says which server could not be
 * read, also when nothing is listed: an unreachable hub must not look like an
 * empty inbox.
 *
 * The real `InboxProvider` and `InboxNavigation` run inside a real router.
 * Mocks, and why: the REST client's inbox read (no daemon here; it answers the
 * response under test).
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { InboxProvider } from '../../../contexts/InboxContext';
import { InboxNavigation, StatusBarInbox } from '../InboxNavigation';

const inboxResponse = vi.hoisted(() => ({ current: {} as Record<string, unknown> }));

vi.mock('../../../lib/api', () => ({
  apiClient: { getInbox: async () => inboxResponse.current },
}));

afterEach(cleanup);

function item(id: string, position: number, server?: string) {
  return {
    id: `${id}@1`,
    kind: 'blocked_question',
    session: { id, agent: 'Claude', status: 'running', label: `Fix the build (${id})` },
    priority: 'normal',
    effectivePriority: 'normal',
    position,
    explanation: 'normal priority',
    enteredAt: new Date(Date.now() - 60_000).toISOString(),
    ...(server ? { server } : {}),
  };
}

async function openList(
  response: { items: unknown[]; degraded?: unknown[] },
  Nav: () => ReturnType<typeof InboxNavigation> = () => <InboxNavigation />,
) {
  inboxResponse.current = { generatedAt: new Date().toISOString(), ...response };
  const history = createMemoryHistory();
  history.set({ value: '/' });
  render(() => (
    <MemoryRouter history={history}>
      <Route
        path="*"
        component={() => (
          <InboxProvider>
            <Nav />
          </InboxProvider>
        )}
      />
    </MemoryRouter>
  ));
  const items = response.items.length;
  if (items > 0) {
    await waitFor(() =>
      expect(screen.getByTestId('input-required-trigger').textContent).toMatch(/\d/),
    );
  } else {
    await new Promise(resolve => setTimeout(resolve, 20));
  }
  fireEvent.click(screen.getByTestId('input-required-trigger'));
  return screen.findByTestId('inbox-list');
}

describe('the inbox list of a daemon connected to a hub (DAPP-AREQ3 item 3)', () => {
  it('dapp_areq3_a_hub_item_names_its_server_and_a_local_one_none', async () => {
    const list = await openList({
      items: [item('local-1', 1), item('hub-1', 2, 'macbook-2012')],
    });
    const rows = list.querySelectorAll('[data-testid="inbox-list-item"]');
    expect(rows).toHaveLength(2);
    expect(rows[0]!.querySelector('[data-testid="inbox-list-item-server"]')).toBeNull();
    expect(rows[1]!.querySelector('[data-testid="inbox-list-item-server"]')?.textContent).toContain(
      'macbook-2012',
    );
  });

  it('dapp_areq3_a_server_that_could_not_be_read_is_named_beside_the_items', async () => {
    const list = await openList({
      items: [item('local-1', 1)],
      degraded: [{ server: 'macbook-2012', reason: 'no answer within 5 s' }],
    });
    const notice = list.querySelector('[data-testid="inbox-list-degraded"]');
    expect(notice?.textContent).toContain('macbook-2012 could not be read');
    expect(notice?.textContent).toContain('its items are not shown');
    expect(notice?.getAttribute('title')).toContain('no answer within 5 s');
  });

  it('dapp_areq3_an_empty_list_with_an_unreachable_hub_does_not_say_nothing_waits', async () => {
    const list = await openList({
      items: [],
      degraded: [{ server: 'macbook-2012', reason: 'connection refused' }],
    });
    expect(list.textContent).not.toContain('Nothing waits for you.');
    expect(list.querySelector('[data-testid="inbox-list-degraded"]')?.textContent).toContain(
      'macbook-2012 could not be read',
    );
  });

  it('dapp_areq3_a_daemon_without_a_fleet_keeps_the_old_list', async () => {
    const list = await openList({ items: [] });
    expect(list.textContent).toContain('Nothing waits for you.');
    expect(list.querySelector('[data-testid="inbox-list-degraded"]')).toBeNull();
  });
});

describe('the inbox in the status bar (operator, 2026-11-18)', () => {
  it('is compact and opens its list upward, fixed above the bar and within the window', async () => {
    const list = await openList({ items: [item('local-1', 1)] }, () => <StatusBarInbox />);
    const nav = screen.getByTestId('inbox-navigation');
    expect(nav.getAttribute('data-placement')).toBe('above');
    // The bar's one line: 20 px controls.
    expect(screen.getByTestId('inbox-prev').className.split(/\s+/)).toContain('h-5');
    expect(screen.getByTestId('inbox-next').className.split(/\s+/)).toContain('h-5');
    expect(screen.getByTestId('input-required-trigger').className.split(/\s+/)).toContain('h-5');
    // Fixed to the viewport (the bar clips), its bottom above the controls.
    expect(list.className.split(/\s+/)).toContain('fixed');
    expect(list.className).not.toContain('top-full');
    expect(list.style.bottom).toMatch(/px$/);
    expect(list.style.maxHeight).toMatch(/px$/);
    // The accessible names and the shortcuts' hints stay.
    expect(screen.getByTestId('inbox-prev').getAttribute('aria-label')).toBe('Previous inbox item');
    expect(screen.getByTestId('inbox-next').getAttribute('title')).toBe(
      'Next item waiting for you (Alt+])',
    );
  });
});
