/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Notes page View over its ViewModel (specs/WebUI-PRD.md WNOTES-AREQ1):
 * the browse page's shell, each note as a card of the shell's card list, the
 * status choice, the focused note in the right sidebar, and delete with its
 * confirmation.
 *
 * Mock justification: the notes API is the in-memory stand-in of
 * `stand-ins/notes.ts` and the left sidebar the stand-in sidebar over the
 * fixture home API (WTA-AREQ4, services only); the real routes are exercised
 * by the phone e2e suite. Navigation is captured the way the route's router
 * would apply it (`?note=` into a signal).
 */

import { MetaProvider } from '@solidjs/meta';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import { createStandInNotesListServices } from '../../../stand-ins/notes';
import { NotesPageView } from '../NotesPageView';
import { createNotesPageVM } from '../notes-page-vm';

afterEach(cleanup);

function show(
  options: Omit<Parameters<typeof createStandInNotesListServices>[0], 'navigate'> = {},
  note?: string,
  sidebars: { left?: boolean; right?: boolean } = { left: false, right: true },
) {
  const visits: string[] = [];
  const [focus, setFocus] = createSignal<string | undefined>(note);
  const navigate = (path: string) => {
    visits.push(path);
    const url = new URL(path, 'http://test.local');
    if (url.pathname === '/notes') setFocus(url.searchParams.get('note') ?? undefined);
  };
  const history = createMemoryHistory();
  history.set({ value: '/notes' });
  render(() => (
    <MetaProvider>
      <MemoryRouter history={history}>
        <Route
          path="/notes"
          component={() => (
            <NotesPageView
              vm={createNotesPageVM(createStandInNotesListServices({ ...options, navigate }), {
                note: focus,
                sidebars,
              })}
            />
          )}
        />
      </MemoryRouter>
    </MetaProvider>
  ));
  return { visits, focus };
}

const cards = () => screen.queryAllByTestId('notes-item');

describe('NotesPageView', () => {
  it('wnotes_areq1_is_drawn_in_the_browse_pages_shell', async () => {
    show();
    await screen.findAllByTestId('notes-item');
    expect(screen.getByTestId('notes-page')).toBeTruthy();
    expect(screen.getByTestId('notes-top-bar')).toBeTruthy();
    expect(screen.getByTestId('notes-shell')).toBeTruthy();
    expect(screen.getByTestId('notes-status-bar')).toBeTruthy();
    expect(screen.getByTestId('session-search')).toBeTruthy();
    // The shell's card list: one listbox, one Tab stop, each note an option.
    const list = screen.getByTestId('notes-list');
    expect(list.getAttribute('role')).toBe('listbox');
    expect(list.getAttribute('tabindex')).toBe('0');
    expect(cards()[0]!.getAttribute('role')).toBe('option');
    // The status choice and Record sit in the centre column, above the cards.
    const center = screen.getByTestId('notes-page-center');
    expect(within(center).getByTestId('notes-status-unreviewed')).toBeTruthy();
    expect(within(center).getByTestId('notes-record').getAttribute('href')).toBe(
      '/notes/new?from=/notes',
    );
  });

  it("shows each note's lines: age, surface, page in focus, secrets removed, a failure", async () => {
    show();
    const items = await screen.findAllByTestId('notes-item');
    expect(items).toHaveLength(3);
    const [plain, withContext, failed] = items as [HTMLElement, HTMLElement, HTMLElement];
    const transcript = within(plain).getByTestId('notes-item-transcript');
    expect(transcript.textContent).toContain('nightly backup');
    // A card shows the first three lines of its transcript.
    expect(transcript.className).toContain('line-clamp-3');
    expect(within(plain).getByText(/3h ago/)).toBeTruthy();
    expect(within(plain).getByTestId('notes-item-surface').textContent).toBe('phone-app');
    expect(within(plain).queryByTestId('notes-item-context')).toBeNull();
    const link = within(withContext).getByTestId('notes-item-context');
    expect(link.getAttribute('href')).toBe('/tasks/stand-in-task');
    expect(within(withContext).getByTestId('notes-item-redactions').textContent).toBe(
      '1 secret removed',
    );
    expect(within(failed).getByTestId('notes-item-failed').textContent).toBe(
      "Couldn't transcribe this note: the transcription service did not answer",
    );
    expect(within(failed).queryByTestId('notes-item-transcript')).toBeNull();
    expect(within(plain).getByTestId('notes-item-audio').getAttribute('src')).toBe(
      'data:audio/wav;base64,',
    );
  });

  it('switches to All, which shows the note whose audio is gone, and records the choice', async () => {
    const { visits } = show();
    await screen.findAllByTestId('notes-item');
    expect(screen.getByTestId('notes-status-unreviewed').getAttribute('aria-pressed')).toBe('true');
    fireEvent.click(screen.getByTestId('notes-status-all'));
    await waitFor(() => expect(cards()).toHaveLength(4));
    expect(screen.getByTestId('notes-status-all').getAttribute('aria-pressed')).toBe('true');
    expect(screen.getByTestId('notes-item-no-audio').textContent).toBe('Audio no longer kept');
    expect(visits).toEqual(['/notes?status=all']);
  });

  it('deletes a note only after its confirmation; Keep leaves it', async () => {
    const { visits } = show();
    const [first] = await screen.findAllByTestId('notes-item');
    fireEvent.click(within(first!).getByTestId('notes-item-delete'));
    // A control in a card is the card's, not a click that focuses it.
    expect(visits).toEqual([]);
    expect(within(first!).getByText('Delete this note and its audio?')).toBeTruthy();
    fireEvent.click(within(first!).getByTestId('notes-item-delete-cancel'));
    expect(cards()).toHaveLength(3);
    fireEvent.click(within(first!).getByTestId('notes-item-delete'));
    fireEvent.click(within(first!).getByTestId('notes-item-delete-confirm'));
    await waitFor(() => expect(cards()).toHaveLength(2));
  });

  it('wnotes_areq1_a_click_on_a_card_focuses_it_and_the_contents_show_it_in_full', async () => {
    const page = show({}, undefined, { left: false, right: false });
    await screen.findAllByTestId('notes-item');
    expect(screen.queryByTestId('notes-contents-note')).toBeNull();
    fireEvent.click(cards()[1]!);
    expect(page.focus()).toBe('note-2');
    expect(cards()[1]!.getAttribute('aria-selected')).toBe('true');
    const shown = await screen.findByTestId('notes-contents-note');
    expect(shown.getAttribute('data-note-id')).toBe('note-2');
    expect(within(shown).getByTestId('notes-contents-transcript').textContent).toContain(
      'rotate it before Friday',
    );
    expect(within(shown).getByTestId('notes-contents-transcript').className).not.toContain(
      'line-clamp',
    );
    expect(within(shown).getByTestId('notes-contents-redactions').textContent).toBe(
      '1 secret removed',
    );
    expect(within(shown).getByTestId('notes-contents-surface').textContent).toBe('webui');
    expect(within(shown).getByTestId('notes-contents-context').getAttribute('href')).toBe(
      '/tasks/stand-in-task',
    );
    expect(within(shown).getByTestId('notes-contents-audio')).toBeTruthy();
  });

  it('wnotes_areq1_note_in_the_url_focuses_it; delete from the contents moves on', async () => {
    const page = show({}, 'note-1');
    const shown = await screen.findByTestId('notes-contents-note');
    expect(shown.getAttribute('data-note-id')).toBe('note-1');
    fireEvent.click(within(shown).getByTestId('notes-contents-delete'));
    expect(within(shown).getByText('Delete this note and its audio?')).toBeTruthy();
    fireEvent.click(within(shown).getByTestId('notes-contents-delete-confirm'));
    await waitFor(() => expect(cards()).toHaveLength(2));
    expect(page.focus()).toBe('note-2');
    await waitFor(() =>
      expect(screen.getByTestId('notes-contents-note').getAttribute('data-note-id')).toBe('note-2'),
    );
  });

  it('wnotes_areq1_a_failed_delete_says_so_in_the_contents', async () => {
    show({ failDelete: true }, 'note-3');
    const shown = await screen.findByTestId('notes-contents-note');
    expect(within(shown).getByTestId('notes-contents-failed').textContent).toContain(
      "Couldn't transcribe this note",
    );
    fireEvent.click(within(shown).getByTestId('notes-contents-delete'));
    fireEvent.click(within(shown).getByTestId('notes-contents-delete-confirm'));
    expect((await within(shown).findByTestId('notes-contents-delete-error')).textContent).toContain(
      'HTTP 500',
    );
    expect(cards()).toHaveLength(3);
  });

  it('wnotes_areq1_j_k_and_escape_move_the_focus', async () => {
    const page = show();
    await screen.findAllByTestId('notes-item');
    fireEvent.keyDown(document.body, { key: 'j' });
    expect(page.focus()).toBe('note-1');
    fireEvent.keyDown(document.body, { key: 'j' });
    expect(page.focus()).toBe('note-2');
    fireEvent.keyDown(document.body, { key: 'k' });
    expect(page.focus()).toBe('note-1');
    fireEvent.keyDown(document.body, { key: 'Escape' });
    expect(page.focus()).toBeUndefined();
  });

  it('wnotes_areq1_enter_moves_the_keyboard_into_the_focused_note', async () => {
    show({}, 'note-1');
    await screen.findAllByTestId('notes-item');
    const list = screen.getByTestId('notes-list');
    list.focus();
    fireEvent.keyDown(list, { key: 'Enter' });
    expect(document.activeElement).toBe(within(cards()[0]!).getByTestId('notes-item-delete'));
  });

  it('says when the list cannot be read, and offers Retry', async () => {
    show({ failList: true });
    expect((await screen.findByTestId('notes-error')).textContent).toContain('HTTP 503');
    expect(screen.getByTestId('notes-retry')).toBeTruthy();
  });

  it('says there are no unreviewed notes, and offers to record one', async () => {
    show({ notes: [] });
    expect((await screen.findByTestId('notes-empty')).textContent).toBe('No unreviewed notes');
    expect(screen.getByTestId('notes-record').getAttribute('href')).toBe('/notes/new?from=/notes');
  });
});
