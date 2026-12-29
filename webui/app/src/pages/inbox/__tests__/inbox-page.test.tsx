/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox page (specs/WebUI-PRD.md, WINBOX-REQ1): the production View and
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
  initialQuery?: string,
) {
  const [item, setItem] = createSignal<string | undefined>(initialItem);
  const [query, setQuery] = createSignal<string | undefined>(initialQuery);
  const navigate = (path: string) => {
    const url = new URL(path, 'http://test.local');
    if (url.pathname === '/inbox') {
      setItem(url.searchParams.get('item') ?? undefined);
      setQuery(url.searchParams.get('q') ?? undefined);
    }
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
          query,
          sidebars,
          ...(refreshMs ? { refreshMs } : {}),
        })}
      />
    </MetaProvider>
  ));
  return { item, query, services };
}

const cards = () => screen.queryAllByTestId('inbox-page-card');
const cardIds = () => cards().map(card => card.getAttribute('data-item-key'));

afterEach(cleanup);

describe('inbox page', () => {
  it('winbox_req1_lists_every_item_as_a_card_in_the_servers_order', async () => {
    renderPage({ items });
    await waitFor(() => expect(cards()).toHaveLength(items.length));
    expect(cardIds()).toEqual(items.map(i => i.session!.id));
    expect(screen.getByTestId('inbox-page-count').textContent).toBe(`${items.length} waiting`);
    // The browse page's card list: one listbox, its cards its options.
    const list = screen.getByTestId('inbox-page-list');
    expect(list.getAttribute('role')).toBe('listbox');
    expect(cards()[0]!.getAttribute('role')).toBe('option');
  });

  it('winbox_req1_a_click_on_a_card_shows_it_in_the_right_sidebar', async () => {
    const page = renderPage({ items }, undefined, { left: false, right: false });
    await waitFor(() => expect(cards().length).toBeGreaterThan(0));
    expect(screen.queryByTestId('inbox-page-item')).toBeNull();
    fireEvent.click(cards()[1]!);
    expect(page.item()).toBe(b.session!.id);
    const shown = await screen.findByTestId('inbox-page-item');
    expect(shown.getAttribute('data-session-id')).toBe(b.session!.id);
    expect(cards()[1]!.getAttribute('aria-selected')).toBe('true');
  });

  it('winbox_req1_the_link_in_a_card_loads_the_right_sidebar_not_the_page', async () => {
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

  it('winbox_req1_open_session_opens_the_items_page', async () => {
    const page = renderPage({ items }, a.session!.id);
    fireEvent.click(await screen.findByTestId('inbox-page-open-session'));
    expect(page.services.opened.map(i => i.session!.id)).toEqual([a.session!.id]);
  });

  it('winbox_req2_keys_move_the_focus_and_enter_moves_into_the_cards_form', async () => {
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

  it('winbox_req2_keys_typed_into_a_cards_form_are_the_forms', async () => {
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

  it('winbox_req2_collapse_all_shows_the_summaries_and_a_click_expands_one', async () => {
    renderPage({ items: [a, b] }, undefined, { left: false, right: false });
    await waitFor(() => expect(screen.getAllByTestId('inbox-card-body')).toHaveLength(2));
    fireEvent.click(screen.getByTestId('inbox-page-expand-all'));
    expect(screen.queryAllByTestId('inbox-card-body')).toHaveLength(0);
    expect(screen.getByTestId('inbox-page-expand-all').textContent).toBe('Expand all');
    fireEvent.click(cards()[1]!);
    expect(screen.getAllByTestId('inbox-card-body')).toHaveLength(1);
  });

  it('winbox_req2_answering_a_question_in_its_card', async () => {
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

  it('winbox_req3_peek_reads_the_session_only_when_opened', async () => {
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

  it('winbox_req1_a_refresh_is_held_behind_the_quiet_control', async () => {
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

  it('winbox_req1_empty_loading_and_error_states', async () => {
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

describe('inbox page search (WINBOX-REQ4; INBP-14..INBP-18)', () => {
  const tagged = (shown: InboxItem, tags: string[]): InboxItem => ({ ...shown, tags });
  const searchItems = [tagged(a, ['bios']), tagged(b, ['release-gate']), tagged(c, ['BIOS']), d];
  const count = () => screen.getByTestId('inbox-page-count').textContent;
  const next = () => screen.getByTestId('inbox-page-next') as HTMLButtonElement;
  const back = () => screen.getByTestId('inbox-page-back') as HTMLButtonElement;

  it('winbox_req4_back_and_next_walk_the_matches_k_of_m', async () => {
    const { item } = renderPage(
      { items: searchItems },
      undefined,
      undefined,
      undefined,
      'tag:bios',
    );
    await waitFor(() => expect(cardIds()).toEqual([a.session!.id, c.session!.id]));
    expect(count()).toBe('2 matching');
    expect(back().disabled).toBe(true);
    expect(next().disabled).toBe(false);

    fireEvent.click(next());
    await waitFor(() => expect(item()).toBe(a.session!.id));
    expect(count()).toBe('1 of 2 matching');
    fireEvent.click(next());
    // Next steps over b, which does not match.
    await waitFor(() => expect(item()).toBe(c.session!.id));
    expect(count()).toBe('2 of 2 matching');
    expect(next().disabled).toBe(true);
    fireEvent.click(back());
    await waitFor(() => expect(item()).toBe(a.session!.id));
    expect(count()).toBe('1 of 2 matching');
    expect(back().disabled).toBe(true);
  });

  it('winbox_req4_a_search_nothing_matches_shows_the_empty_match', async () => {
    const { query } = renderPage(
      { items: searchItems },
      undefined,
      undefined,
      undefined,
      'tag:nothing',
    );
    const empty = await screen.findByTestId('inbox-page-no-match');
    expect(empty.textContent).toContain('No waiting item matches tag:nothing');
    expect(cards()).toHaveLength(0);
    expect(count()).toBe('0 matching');
    expect(next().disabled).toBe(true);
    expect(back().disabled).toBe(true);
    fireEvent.click(screen.getByTestId('inbox-page-clear-search'));
    await waitFor(() => expect(cards()).toHaveLength(searchItems.length));
    expect(query()).toBeUndefined();
    expect(screen.queryByTestId('inbox-page-no-match')).toBeNull();
  });

  it('winbox_req4_a_pill_in_a_card_sets_the_search_and_focuses_the_first_match', async () => {
    const { query, item } = renderPage({ items: searchItems });
    await waitFor(() => expect(cards()).toHaveLength(searchItems.length));
    // c's tag is `BIOS`; its search matches a (first) and c.
    const card = cards().find(el => el.getAttribute('data-item-key') === c.session!.id)!;
    fireEvent.click(within(card).getByTestId('inbox-tag-pill'));
    await waitFor(() => expect(query()).toBe('tag:BIOS'));
    await waitFor(() => expect(cardIds()).toEqual([a.session!.id, c.session!.id]));
    // The first match is focused, not the card the pill sits in: the click
    // was the pill's own, not the card's.
    expect(item()).toBe(a.session!.id);
    // A pill whose search excludes the focused card moves to its first match.
    fireEvent.click(screen.getByTestId('inbox-page-search-clear'));
    await waitFor(() => expect(cards()).toHaveLength(searchItems.length));
    const bCard = cards().find(el => el.getAttribute('data-item-key') === b.session!.id)!;
    fireEvent.click(within(bCard).getByTestId('inbox-tag-pill'));
    await waitFor(() => expect(query()).toBe('tag:release-gate'));
    await waitFor(() => expect(cardIds()).toEqual([b.session!.id]));
    expect(item()).toBe(b.session!.id);
    // The session pill searches by the session's id.
    const sessionPill = within(cards()[0]!).getByTestId('inbox-session-pill');
    fireEvent.click(sessionPill);
    await waitFor(() => expect(query()).toBe(`session:${b.session!.id}`));
    expect(cardIds()).toEqual([b.session!.id]);
  });

  it('winbox_req4_enter_and_space_on_a_pill_are_the_pills_own', async () => {
    const { query, item } = renderPage({ items: searchItems }, a.session!.id);
    await waitFor(() => expect(cards()).toHaveLength(searchItems.length));
    const card = cards().find(el => el.getAttribute('data-item-key') === a.session!.id)!;
    const pill = within(card).getByTestId('inbox-tag-pill');
    pill.focus();
    // The page's list keys leave Enter and Space to a focused button: neither
    // opens the card's form nor peeks; the browser then clicks the button.
    fireEvent.keyDown(pill, { key: 'Enter' });
    fireEvent.keyDown(pill, { key: ' ' });
    expect(document.activeElement).toBe(pill);
    expect(query()).toBeUndefined();
    fireEvent.click(pill);
    await waitFor(() => expect(query()).toBe('tag:bios'));
    // The focused card still matches: it stays focused.
    expect(item()).toBe(a.session!.id);
  });
});

describe('inbox page search field (INBP-14)', () => {
  const tagged = (shown: InboxItem, tags: string[]): InboxItem => ({ ...shown, tags });
  const searchItems = [tagged(a, ['bios']), tagged(b, ['release-gate']), c];
  const field = () => screen.getByTestId('inbox-page-search') as HTMLInputElement;
  const type = (text: string) => fireEvent.input(field(), { target: { value: text } });
  const sleep = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));

  it('inbp14_typing_across_the_debounce_keeps_every_keystroke', async () => {
    const { query } = renderPage({ items: searchItems });
    await waitFor(() => expect(cards()).toHaveLength(searchItems.length));
    // Several keystrokes inside one debounce: none is reset.
    type('b');
    type('bi');
    expect(field().value).toBe('bi');
    expect(query()).toBeUndefined();
    await waitFor(() => expect(query()).toBe('bi'));
    expect(field().value).toBe('bi');
    // Typing on after the debounce applied: the URL's echo of `bi` does not
    // take the newer text away.
    type('bio');
    type('bios');
    await sleep(0);
    expect(field().value).toBe('bios');
    await waitFor(() => expect(query()).toBe('bios'));
    expect(field().value).toBe('bios');
    await waitFor(() => expect(cardIds()).toEqual([a.session!.id]));
  });

  it('inbp14_enter_applies_the_search_at_once', async () => {
    const { query } = renderPage({ items: searchItems });
    await waitFor(() => expect(cards()).toHaveLength(searchItems.length));
    type('tag:release-gate');
    fireEvent.keyDown(field(), { key: 'Enter' });
    // No wait for the debounce.
    expect(query()).toBe('tag:release-gate');
    await waitFor(() => expect(cardIds()).toEqual([b.session!.id]));
    // The debounce that was pending does not apply anything else later.
    await sleep(200);
    expect(query()).toBe('tag:release-gate');
    expect(field().value).toBe('tag:release-gate');
  });

  it('inbp14_escape_clears_the_field_and_the_search', async () => {
    const { query } = renderPage(
      { items: searchItems },
      undefined,
      undefined,
      undefined,
      'tag:bios',
    );
    await waitFor(() => expect(cardIds()).toEqual([a.session!.id]));
    expect(field().value).toBe('tag:bios');
    fireEvent.keyDown(field(), { key: 'Escape' });
    expect(field().value).toBe('');
    await waitFor(() => expect(query()).toBeUndefined());
    await waitFor(() => expect(cards()).toHaveLength(searchItems.length));
  });

  it('inbp14_a_search_set_from_outside_the_field_is_shown_in_it', async () => {
    const { query } = renderPage({ items: searchItems });
    await waitFor(() => expect(cards()).toHaveLength(searchItems.length));
    // A pending keystroke debounce is cancelled when an outside pill sets the search.
    type('bi');
    const card = cards().find(el => el.getAttribute('data-item-key') === b.session!.id)!;
    fireEvent.click(within(card).getByTestId('inbox-tag-pill'));
    await waitFor(() => expect(query()).toBe('tag:release-gate'));
    await waitFor(() => expect(field().value).toBe('tag:release-gate'));
    await sleep(200);
    expect(query()).toBe('tag:release-gate');
    expect(field().value).toBe('tag:release-gate');
  });
});
