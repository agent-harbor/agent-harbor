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
  createStandInInboxCardServices,
  createStandInInboxPageServices,
  storyInboxPageItems,
  storyNoteItem,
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
const cardIds = () => cards().map(card => card.getAttribute('data-item-key'));

afterEach(cleanup);

describe('inbox page', () => {
  it('winbox_areq1_lists_every_item_as_a_card_in_the_servers_order', async () => {
    renderPage({ items });
    await waitFor(() => expect(cards()).toHaveLength(items.length));
    expect(cardIds()).toEqual(items.map(i => i.session!.id));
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
    expect(page.item()).toBe(b.session!.id);
    const shown = await screen.findByTestId('inbox-page-item');
    expect(shown.getAttribute('data-session-id')).toBe(b.session!.id);
    expect(cards()[1]!.getAttribute('aria-selected')).toBe('true');
  });

  it('winbox_areq1_the_link_in_a_card_loads_the_right_sidebar_not_the_page', async () => {
    const page = renderPage({ items });
    await waitFor(() => expect(cards().length).toBeGreaterThan(0));
    const link = within(cards()[2]!).getByTestId('inbox-page-card-link') as HTMLAnchorElement;
    expect(link.getAttribute('href')).toBe(`/tasks/${c.session!.id}`);
    const notCancelled = fireEvent.click(link);
    expect(notCancelled).toBe(false);
    expect(page.item()).toBe(c.session!.id);
    expect((await screen.findByTestId('inbox-page-item')).getAttribute('data-session-id')).toBe(
      c.session!.id,
    );
    expect(page.services.opened).toEqual([]);
  });

  it('winbox_areq1_open_session_opens_the_items_page', async () => {
    const page = renderPage({ items }, a.session!.id);
    fireEvent.click(await screen.findByTestId('inbox-page-open-session'));
    expect(page.services.opened.map(i => i.session!.id)).toEqual([a.session!.id]);
  });

  it('winbox_areq2_keys_move_the_focus_and_enter_moves_into_the_cards_form', async () => {
    const page = renderPage({ items }, undefined, { left: false, right: false });
    await waitFor(() => expect(cards().length).toBeGreaterThan(0));
    fireEvent.keyDown(document, { key: 'j' });
    fireEvent.keyDown(document, { key: 'ArrowDown' });
    expect(page.item()).toBe(b.session!.id);
    const list = screen.getByTestId('inbox-page-list');
    expect(list.getAttribute('aria-activedescendant')).toBe(cards()[1]!.id);
    // Enter outside the list is not the list's.
    const outside = document.activeElement;
    fireEvent.keyDown(document, { key: 'Enter' });
    expect(document.activeElement).toBe(outside);
    list.focus();
    fireEvent.keyDown(list, { key: 'Enter' });
    // The keyboard is in the focused card's form now, on its first control.
    expect(
      within(cards()[1]!).getByTestId('inbox-card-body').contains(document.activeElement),
    ).toBe(true);
    // Escape returns it to the list.
    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(document.activeElement).toBe(list);
  });

  it('winbox_areq2_keys_typed_into_a_cards_form_are_the_forms', async () => {
    const page = renderPage({ items: [a, b] }, a.session!.id);
    const body = await screen.findAllByTestId('inbox-card-body');
    const field = await waitFor(() => {
      const found = body[0]!.querySelector('textarea, input[type="text"]');
      expect(found).not.toBeNull();
      return found as HTMLElement;
    });
    field.focus();
    fireEvent.keyDown(field, { key: 'j' });
    fireEvent.keyDown(field, { key: 'p' });
    expect(page.item()).toBe(a.session!.id);
    expect(screen.queryByTestId('inbox-card-peek')).toBeNull();
  });

  it('winbox_areq2_collapse_all_shows_the_summaries_and_a_click_expands_one', async () => {
    renderPage({ items: [a, b] }, undefined, { left: false, right: false });
    await waitFor(() => expect(screen.getAllByTestId('inbox-card-body')).toHaveLength(2));
    fireEvent.click(screen.getByTestId('inbox-page-expand-all'));
    expect(screen.queryAllByTestId('inbox-card-body')).toHaveLength(0);
    expect(screen.getByTestId('inbox-page-expand-all').textContent).toBe('Expand all');
    fireEvent.click(cards()[1]!);
    expect(screen.getAllByTestId('inbox-card-body')).toHaveLength(1);
  });

  it('winbox_areq2_answering_a_question_in_its_card', async () => {
    const cardServices = createStandInInboxCardServices();
    renderPage({ items: [a, c], cards: cardServices }, a.session!.id);
    // `a` is a blocked question: the task page's question form.
    const field = await waitFor(() => {
      const found = cards()[0]!.querySelector('textarea');
      expect(found).not.toBeNull();
      return found as HTMLTextAreaElement;
    });
    fireEvent.input(field, { target: { value: 'Postgres' } });
    fireEvent.click(within(cards()[0]!).getByTestId('agent-question-submit'));
    await screen.findByTestId('inbox-card-answered');
    expect(cardServices.calls.answers).toEqual([
      expect.objectContaining({ sessionId: a.session!.id, answer: { text: 'Postgres' } }),
    ]);
    // It keeps its slot.
    expect(cardIds()).toEqual([a, c].map(i => i.session!.id));
  });

  it('winbox_areq3_peek_reads_the_session_only_when_opened', async () => {
    const cardServices = createStandInInboxCardServices();
    renderPage({ items: [a, b], cards: cardServices });
    await waitFor(() => expect(cards()).toHaveLength(2));
    expect(cardServices.calls.peeks).toEqual([]);
    fireEvent.click(within(cards()[1]!).getByTestId('inbox-card-peek-toggle'));
    const peek = await screen.findByTestId('inbox-card-peek');
    expect(cardServices.calls.peeks).toEqual([b.session!.id]);
    fireEvent.keyDown(peek, { key: 'Escape' });
    expect(screen.queryByTestId('inbox-card-peek')).toBeNull();
  });

  it('winbox_areq1_a_refresh_is_held_behind_the_quiet_control', async () => {
    const page = renderPage(
      {
        reads: [
          [a, b, c],
          [d, c, a, b],
        ],
      },
      b.session!.id,
      { left: false, right: true },
      40,
    );
    await waitFor(() => expect(cards()).toHaveLength(3));
    const apply = await screen.findByTestId('inbox-page-apply', {}, { timeout: 2000 });
    expect(apply.textContent).toBe('1 new · order changed');
    // Nothing moved while it waited.
    expect(cardIds()).toEqual([a, b, c].map(i => i.session!.id));
    fireEvent.click(apply);
    expect(cardIds()).toEqual([d, c, a, b].map(i => i.session!.id));
    expect(page.item()).toBe(b.session!.id);
    expect(
      screen
        .getByTestId('inbox-page-list')
        .querySelector('[aria-selected="true"]')!
        .getAttribute('data-session-id'),
    ).toBe(b.session!.id);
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

  // specs/Inbox-Prioritization.md § Inbox Items, `unreviewed_note`: one item
  // per unreviewed note, no session; opening it opens the Notes page focused
  // on the note.
  describe('an unreviewed note', () => {
    const NOTE = '0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f';
    const withNote = () => [a, storyNoteItem(NOTE, 'rotate the deploy key')];

    it('is a card named by its note, linking to the Notes page focused on it', async () => {
      renderPage({ items: withNote() });
      await waitFor(() => expect(cards()).toHaveLength(2));
      expect(cardIds()).toEqual([a.session!.id, `note:${NOTE}`]);
      const card = cards()[1]!;
      expect(card.getAttribute('data-session-id')).toBeNull();
      const link = within(card).getByTestId('inbox-page-card-link');
      expect(link.textContent).toBe('Note · rotate the deploy key');
      expect(link.getAttribute('href')).toBe(`/notes?note=${NOTE}`);
      // No session, so no activity to peek at.
      expect(within(card).queryByTestId('inbox-card-peek-toggle')).toBeNull();
      expect(within(card).getByTestId('inbox-card-open-note').getAttribute('href')).toBe(
        `/notes?note=${NOTE}`,
      );
    });

    it('focused, shows how long it has waited and offers to review it', async () => {
      const page = renderPage({ items: withNote() }, `note:${NOTE}`);
      const shown = await screen.findByTestId('inbox-page-item');
      expect(shown.getAttribute('data-item-key')).toBe(`note:${NOTE}`);
      expect(shown.textContent).toContain('Note · rotate the deploy key');
      expect(shown.textContent).toContain('2. in the inbox · waiting 2 hours');
      // No session: no changes sidebar.
      fireEvent.click(within(shown).getByTestId('inbox-page-open-session'));
      expect(page.services.opened.map(i => i.id)).toEqual([`note:${NOTE}`]);
    });

    it("says when a note couldn't be transcribed", async () => {
      renderPage({ items: [storyNoteItem(NOTE, null)] });
      await waitFor(() => expect(cards()).toHaveLength(1));
      expect(within(cards()[0]!).getByTestId('inbox-page-card-link').textContent).toBe(
        "Note · couldn't transcribe",
      );
    });
  });
});
