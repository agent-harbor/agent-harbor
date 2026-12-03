/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox page (specs/WebUI-PRD.md, WINBOX-AREQ1): the production View and
 * ViewModel over the stand-in services, with navigation captured the way the
 * route's router would apply it.
 *
 * Mock justification: the inbox's read is the stand-in's fixed lists
 * (`stand-ins/inbox.tsx`) and the changes sidebar's the mock changes API; the
 * REST calls are covered by js-libs/rest-client and the changes sidebar's own
 * tests.
 */

import { MetaProvider } from '@solidjs/meta';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';
import type { InboxItem } from '@agent-harbor/rest-client';

import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import {
  createStandInInboxPageServices,
  storyInboxPageItems,
  type StandInInboxPageOptions,
} from '../../../stand-ins/inbox';
import { InboxPageView } from '../InboxPageView';
import { createInboxPageVM } from '../inbox-page-vm';

const items = storyInboxPageItems(5);
const [a, b, c, d] = items as [InboxItem, InboxItem, InboxItem, InboxItem];

function renderPage(
  options: Partial<StandInInboxPageOptions> = {},
  initialItem?: string,
  sidebars: { left?: boolean; right?: boolean } = { left: false, right: true },
  refreshMs?: number,
) {
  const [item, setItem] = createSignal<string | undefined>(initialItem);
  const navigate = (path: string) => {
    const url = new URL(path, 'http://test.local');
    if (url.pathname === '/inbox') setItem(url.searchParams.get('item') ?? undefined);
  };
  const services = createStandInInboxPageServices({
    sidebar: createStandInWorkspaceSidebarServices({
      tree: createFixtureHomeApi(),
      navigate,
      pollMs: 0,
    }),
    navigate,
    ...options,
  });
  render(() => (
    <MetaProvider>
      <InboxPageView
        vm={createInboxPageVM(services, {
          item,
          sidebars,
          ...(refreshMs ? { refreshMs } : {}),
        })}
      />
    </MetaProvider>
  ));
  return { item, services };
}

const cards = () => screen.queryAllByTestId('inbox-page-card');
const cardIds = () => cards().map(card => card.getAttribute('data-session-id'));

afterEach(cleanup);

describe('inbox page', () => {
  it('winbox_areq1_lists_every_item_as_a_card_in_the_servers_order', async () => {
    renderPage({ items });
    await waitFor(() => expect(cards()).toHaveLength(items.length));
    expect(cardIds()).toEqual(items.map(i => i.session.id));
    expect(screen.getByTestId('inbox-page-count').textContent).toBe(`${items.length} waiting`);
    // The browse page's card list: one listbox, its cards its options.
    const list = screen.getByTestId('inbox-page-list');
    expect(list.getAttribute('role')).toBe('listbox');
    expect(cards()[0]!.getAttribute('role')).toBe('option');
  });

  it('winbox_areq1_a_click_on_a_card_shows_it_in_the_right_sidebar', async () => {
    const page = renderPage({ items }, undefined, { left: false, right: false });
    await waitFor(() => expect(cards().length).toBeGreaterThan(0));
    expect(screen.queryByTestId('inbox-page-item')).toBeNull();
    fireEvent.click(cards()[1]!);
    expect(page.item()).toBe(b.session.id);
    const shown = await screen.findByTestId('inbox-page-item');
    expect(shown.getAttribute('data-session-id')).toBe(b.session.id);
    expect(cards()[1]!.getAttribute('aria-selected')).toBe('true');
  });

  it('winbox_areq1_the_link_in_a_card_loads_the_right_sidebar_not_the_page', async () => {
    const page = renderPage({ items });
    await waitFor(() => expect(cards().length).toBeGreaterThan(0));
    const link = within(cards()[2]!).getByTestId('inbox-page-card-link') as HTMLAnchorElement;
    expect(link.getAttribute('href')).toBe(`/tasks/${c.session.id}`);
    const notCancelled = fireEvent.click(link);
    expect(notCancelled).toBe(false);
    expect(page.item()).toBe(c.session.id);
    expect((await screen.findByTestId('inbox-page-item')).getAttribute('data-session-id')).toBe(
      c.session.id,
    );
    expect(page.services.opened).toEqual([]);
  });

  it('winbox_areq1_open_session_opens_the_items_page', async () => {
    const page = renderPage({ items }, a.session.id);
    fireEvent.click(await screen.findByTestId('inbox-page-open-session'));
    expect(page.services.opened.map(i => i.session.id)).toEqual([a.session.id]);
  });

  it('winbox_areq1_keys_move_the_focus_and_enter_opens_from_the_list', async () => {
    const page = renderPage({ items }, undefined, { left: false, right: false });
    await waitFor(() => expect(cards().length).toBeGreaterThan(0));
    fireEvent.keyDown(document, { key: 'j' });
    fireEvent.keyDown(document, { key: 'ArrowDown' });
    expect(page.item()).toBe(b.session.id);
    // Enter outside the list is not the list's.
    fireEvent.keyDown(document, { key: 'Enter' });
    expect(screen.queryByTestId('inbox-page-item')).toBeNull();
    const list = screen.getByTestId('inbox-page-list');
    list.focus();
    fireEvent.keyDown(list, { key: 'Enter' });
    expect((await screen.findByTestId('inbox-page-item')).getAttribute('data-session-id')).toBe(
      b.session.id,
    );
    expect(list.getAttribute('aria-activedescendant')).toBe(cards()[1]!.id);
  });

  it('winbox_areq1_a_refresh_is_held_behind_the_quiet_control', async () => {
    const page = renderPage(
      {
        reads: [
          [a, b, c],
          [d, c, a, b],
        ],
      },
      b.session.id,
      { left: false, right: true },
      40,
    );
    await waitFor(() => expect(cards()).toHaveLength(3));
    const apply = await screen.findByTestId('inbox-page-apply', {}, { timeout: 2000 });
    expect(apply.textContent).toBe('1 new · order changed');
    // Nothing moved while it waited.
    expect(cardIds()).toEqual([a, b, c].map(i => i.session.id));
    fireEvent.click(apply);
    expect(cardIds()).toEqual([d, c, a, b].map(i => i.session.id));
    expect(page.item()).toBe(b.session.id);
    expect(
      screen
        .getByTestId('inbox-page-list')
        .querySelector('[aria-selected="true"]')!
        .getAttribute('data-session-id'),
    ).toBe(b.session.id);
    expect(screen.queryByTestId('inbox-page-apply')).toBeNull();
  });

  it('winbox_areq1_empty_loading_and_error_states', async () => {
    renderPage({ items: [] });
    expect(await screen.findByTestId('inbox-page-empty')).toBeTruthy();
    cleanup();
    renderPage({ pending: true });
    expect(screen.getByTestId('inbox-page-loading')).toBeTruthy();
    cleanup();
    renderPage({ fail: 'connection refused' });
    const error = await screen.findByTestId('inbox-page-error');
    expect(within(error).getByText(/connection refused/)).toBeTruthy();
    expect(within(error).getByTestId('inbox-page-retry')).toBeTruthy();
  });
});
