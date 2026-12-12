/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests of the Notes page's ViewModel (specs/WebUI-PRD.md WNOTES-AREQ1): the
 * status choice kept in the URL, each note's lines, the empty and failed
 * states, delete with its confirmation and failure, and the browse page's
 * focus (`?note=`, j / k / Enter / Escape through the shared card-list keys,
 * the focused note in the right sidebar).
 *
 * Mock justification: the notes API is an in-memory stand-in (WTA-AREQ4,
 * services only), and the browse shell's left sidebar is the stand-in
 * sidebar over the fixture home API (`stand-ins/sidebar.ts`); the real routes
 * are exercised by the phone e2e suite. Navigation is captured the way the
 * route's router would apply it (`?note=` into a signal).
 */

import { createRoot, createSignal } from 'solid-js';
import { describe, expect, it } from 'vitest';

import type { NoteDraft, NoteStatus, NotesApi } from '../../../lib/notes/notes-api';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import {
  createNotesPageVM,
  notesPageHref,
  type NotesPageServices,
  type NotesPageVM,
} from '../notes-page-vm';

const NOW = Date.parse('2026-12-04T12:00:00Z');

function note(over: Partial<NoteDraft> = {}): NoteDraft {
  return {
    id: 'n1',
    captured_at: '2026-12-04T11:55:00Z',
    received_at: '2026-12-04T11:55:02Z',
    surface: 'phone-app',
    context: null,
    transcript: 'buy milk',
    transcription_error: null,
    redactions: 0,
    status: 'unreviewed',
    audio_kept: true,
    ...over,
  };
}

/** Lets pending promises (the list, a delete) settle. */
const settle = () => new Promise(resolve => setTimeout(resolve, 0));

function services(
  byStatus: Partial<Record<NoteStatus, NoteDraft[]>>,
  options: { failList?: boolean; failDelete?: boolean } = {},
) {
  const calls: string[] = [];
  const visits: { path: string; replace: boolean }[] = [];
  const [focus, setFocus] = createSignal<string | undefined>(undefined);
  const api: NotesApi = {
    list: async status => {
      calls.push(`list ${status}`);
      if (options.failList) throw new Error('the notes: HTTP 500');
      return [...(byStatus[status] ?? [])];
    },
    remove: async id => {
      calls.push(`delete ${id}`);
      if (options.failDelete) throw new Error('the note: HTTP 503');
      for (const list of Object.values(byStatus)) {
        const i = list.findIndex(n => n.id === id);
        if (i >= 0) list.splice(i, 1);
      }
    },
    audioUrl: id => `/audio/${id}`,
  };
  // The router: `/notes?note=` lands in the focus signal the route would read.
  const navigate: NotesPageServices['navigate'] = (path, opts) => {
    visits.push({ path, replace: opts?.replace ?? false });
    const url = new URL(path, 'http://test.local');
    if (url.pathname === '/notes') setFocus(url.searchParams.get('note') ?? undefined);
  };
  const value: NotesPageServices = {
    api,
    now: () => NOW,
    navigate,
    sidebar: createStandInWorkspaceSidebarServices({
      tree: createFixtureHomeApi(),
      navigate,
      pollMs: 0,
    }),
  };
  return { value, calls, visits, focus, setFocus };
}

function withVM<T>(
  svc: ReturnType<typeof services>,
  status: string | undefined,
  fn: (vm: NotesPageVM) => Promise<T>,
) {
  return createRoot(async dispose => {
    try {
      return await fn(
        createNotesPageVM(svc.value, {
          status,
          note: svc.focus,
          sidebars: { left: false, right: false },
        }),
      );
    } finally {
      dispose();
    }
  });
}

describe('createNotesPageVM', () => {
  it('lists the unreviewed notes by default, each with its lines', async () => {
    const s = services({
      unreviewed: [
        note({ id: 'a', context: '/tasks/t1', redactions: 1 }),
        note({ id: 'b', transcript: null, transcription_error: 'the model timed out' }),
        note({ id: 'c', audio_kept: false, redactions: 3, surface: 'cli' }),
      ],
    });
    await withVM(s, undefined, async vm => {
      expect(vm.state()).toBe('loading');
      await settle();
      expect(s.calls).toEqual(['list unreviewed']);
      expect(vm.status()).toBe('unreviewed');
      expect(vm.state()).toBe('ready');
      expect(vm.keys()).toEqual(['a', 'b', 'c']);
      const [a, b, c] = vm.notes();
      expect(a).toMatchObject({
        id: 'a',
        age: '5m ago',
        capturedAt: '2026-12-04T11:55:00Z',
        surface: 'phone-app',
        context: '/tasks/t1',
        transcript: 'buy milk',
        failure: null,
        redactions: '1 secret removed',
        audioUrl: '/audio/a',
      });
      expect(b).toMatchObject({
        transcript: null,
        failure: 'the model timed out',
        redactions: null,
      });
      expect(c).toMatchObject({ audioUrl: null, redactions: '3 secrets removed', surface: 'cli' });
    });
  });

  it('only links a page in focus that is a path on this origin', async () => {
    const s = services({
      unreviewed: [
        note({ id: 'a', context: 'https://evil.example/' }),
        note({ id: 'b', context: '//x' }),
      ],
    });
    await withVM(s, undefined, async vm => {
      await settle();
      expect(vm.notes().map(n => n.context)).toEqual([null, null]);
    });
  });

  it('says why a transcription failed even without a reason', async () => {
    const s = services({ unreviewed: [note({ transcript: null, transcription_error: null })] });
    await withVM(s, undefined, async vm => {
      await settle();
      expect(vm.notes()[0]!.failure).toBe('');
    });
  });

  it('opens on the status in the URL, and a new choice reloads and updates the URL', async () => {
    const s = services({ reviewed: [note({ id: 'r', status: 'reviewed' })], all: [] });
    await withVM(s, 'reviewed', async vm => {
      await settle();
      expect(vm.status()).toBe('reviewed');
      expect(vm.notes().map(n => n.id)).toEqual(['r']);
      vm.choose('all');
      expect(vm.state()).toBe('loading');
      await settle();
      expect(s.calls).toEqual(['list reviewed', 'list all']);
      // Replace, not push: the choice is a view of one page, not a step back.
      expect(s.visits).toEqual([{ path: '/notes?status=all', replace: true }]);
      expect(vm.notes()).toEqual([]);
      expect(vm.emptyText()).toBe('No notes');
    });
  });

  it('ignores an unknown status in the URL', async () => {
    const s = services({ unreviewed: [] });
    await withVM(s, 'bogus', async vm => {
      await settle();
      expect(vm.status()).toBe('unreviewed');
      expect(vm.emptyText()).toBe('No unreviewed notes');
    });
  });

  it('names the empty choice', async () => {
    const s = services({ reviewed: [] });
    await withVM(s, 'reviewed', async vm => {
      await settle();
      expect(vm.emptyText()).toBe('No reviewed notes');
    });
  });

  it('says the list could not be read, and reads it again on Retry', async () => {
    const s = services({ unreviewed: [] }, { failList: true });
    await withVM(s, undefined, async vm => {
      await settle();
      expect(vm.state()).toBe('error');
      expect(vm.loadError()).toContain('HTTP 500');
      vm.reload();
      await settle();
      expect(s.calls).toEqual(['list unreviewed', 'list unreviewed']);
    });
  });

  it('deletes only after one confirmation, and drops the note from the list', async () => {
    const s = services({ unreviewed: [note({ id: 'a' }), note({ id: 'b' })] });
    await withVM(s, undefined, async vm => {
      await settle();
      vm.askDelete('a');
      expect(vm.confirming()).toBe('a');
      expect(s.calls).toEqual(['list unreviewed']);
      vm.cancelDelete();
      expect(vm.confirming()).toBeNull();
      vm.askDelete('a');
      await vm.confirmDelete();
      expect(s.calls).toEqual(['list unreviewed', 'delete a']);
      expect(vm.confirming()).toBeNull();
      expect(vm.notes().map(n => n.id)).toEqual(['b']);
      // An unfocused note's delete moves no focus.
      expect(s.visits).toEqual([]);
    });
  });

  it('keeps a note whose delete failed, and says so on it', async () => {
    const s = services({ unreviewed: [note({ id: 'a' })] }, { failDelete: true });
    await withVM(s, undefined, async vm => {
      await settle();
      vm.askDelete('a');
      await vm.confirmDelete();
      expect(vm.notes().map(n => n.id)).toEqual(['a']);
      expect(vm.deleteError('a')).toContain('HTTP 503');
      // Asking again clears the old failure.
      vm.askDelete('a');
      expect(vm.deleteError('a')).toBeNull();
    });
  });

  it('does nothing on confirm with no note asked about', async () => {
    const s = services({ unreviewed: [note()] });
    await withVM(s, undefined, async vm => {
      await settle();
      await vm.confirmDelete();
      expect(s.calls).toEqual(['list unreviewed']);
    });
  });
});

describe('the Notes page as a browse page (WNOTES-AREQ1, "A browse page")', () => {
  const three = () => ({
    unreviewed: [
      note({ id: 'a', transcript: 'first\nsecond\nthird\nfourth' }),
      note({ id: 'b' }),
      note({ id: 'c' }),
    ],
  });

  it('wnotes_areq1_note_in_the_url_focuses_that_note_and_fills_the_contents', async () => {
    const s = services(three());
    s.setFocus('b');
    await withVM(s, undefined, async vm => {
      expect(vm.focused()).toBeNull();
      await settle();
      expect(vm.selected()).toBe('b');
      expect(vm.focused()).toMatchObject({ id: 'b', transcript: 'buy milk' });
      // A note the list does not hold is no focus.
      s.setFocus('gone');
      expect(vm.focused()).toBeNull();
    });
  });

  it('wnotes_areq1_the_focused_note_holds_its_whole_transcript', async () => {
    const s = services(three());
    s.setFocus('a');
    await withVM(s, undefined, async vm => {
      await settle();
      expect(vm.focused()!.transcript).toBe('first\nsecond\nthird\nfourth');
    });
  });

  it('wnotes_areq1_j_and_k_move_the_focus_with_replace', async () => {
    const s = services(three());
    await withVM(s, undefined, async vm => {
      await settle();
      // No focus: j focuses the first note.
      expect(vm.onKey('j', false)).toBe('handled');
      expect(vm.selected()).toBe('a');
      vm.onKey('j', false);
      expect(vm.selected()).toBe('b');
      vm.onKey('k', false);
      expect(vm.selected()).toBe('a');
      // Clamped at the first note: no navigation.
      vm.onKey('k', false);
      expect(vm.selected()).toBe('a');
      expect(s.visits).toEqual([
        { path: '/notes?note=a', replace: true },
        { path: '/notes?note=b', replace: true },
        { path: '/notes?note=a', replace: true },
      ]);
      // Typed into a field: never the list's.
      expect(vm.onKey('j', true)).toBeNull();
      expect(vm.selected()).toBe('a');
    });
  });

  it('wnotes_areq1_the_status_stays_in_the_url_beside_the_focus', async () => {
    const s = services({ all: [note({ id: 'a' }), note({ id: 'b' })] });
    await withVM(s, 'all', async vm => {
      await settle();
      vm.select('b');
      expect(s.visits).toEqual([{ path: '/notes?status=all&note=b', replace: true }]);
      expect(notesPageHref('unreviewed', undefined)).toBe('/notes');
      expect(notesPageHref('reviewed', 'x y')).toBe('/notes?status=reviewed&note=x+y');
    });
  });

  it('wnotes_areq1_enter_moves_into_the_focused_notes_controls_and_escape_clears', async () => {
    const s = services(three());
    await withVM(s, undefined, async vm => {
      await settle();
      // Nothing focused: Enter and Escape are not the list's to take.
      expect(vm.onKey('Enter', false)).toBeNull();
      expect(vm.onKey('Escape', false)).toBeNull();
      vm.select('c');
      expect(vm.onKey('Enter', false)).toBe('focus-card');
      expect(vm.onKey('Escape', false)).toBe('handled');
      expect(vm.selected()).toBeUndefined();
      expect(s.visits.at(-1)).toEqual({ path: '/notes', replace: true });
    });
  });

  it('wnotes_areq1_a_click_on_a_note_focuses_it_and_shows_the_contents', async () => {
    const s = services(three());
    await withVM(s, undefined, async vm => {
      await settle();
      expect(vm.layout().isFilesVisible).toBe(false);
      vm.open('b');
      expect(vm.selected()).toBe('b');
      expect(vm.layout().isFilesVisible).toBe(true);
      // Opening the focused note again navigates no further.
      vm.open('b');
      expect(s.visits).toHaveLength(1);
    });
  });

  it('wnotes_areq1_deleting_the_focused_note_focuses_the_next_one', async () => {
    const s = services(three());
    s.setFocus('b');
    await withVM(s, undefined, async vm => {
      await settle();
      vm.askDelete('b');
      await vm.confirmDelete();
      expect(vm.keys()).toEqual(['a', 'c']);
      expect(vm.selected()).toBe('c');
      expect(s.visits.at(-1)).toEqual({ path: '/notes?note=c', replace: true });
      // The last note: the one before it takes the focus.
      vm.askDelete('c');
      await vm.confirmDelete();
      expect(vm.selected()).toBe('a');
      // The only note: no focus is left.
      vm.askDelete('a');
      await vm.confirmDelete();
      expect(vm.keys()).toEqual([]);
      expect(vm.selected()).toBeUndefined();
      expect(s.visits.at(-1)).toEqual({ path: '/notes', replace: true });
    });
  });

  it('wnotes_areq1_a_failed_delete_keeps_the_focus', async () => {
    const s = services(three(), { failDelete: true });
    s.setFocus('b');
    await withVM(s, undefined, async vm => {
      await settle();
      vm.askDelete('b');
      await vm.confirmDelete();
      expect(vm.selected()).toBe('b');
      expect(vm.deleteError('b')).toContain('HTTP 503');
      expect(s.visits).toEqual([]);
    });
  });

  it('wnotes_areq1_a_new_status_choice_clears_the_focus', async () => {
    const s = services({ ...three(), all: [note({ id: 'a' })] });
    s.setFocus('b');
    await withVM(s, undefined, async vm => {
      await settle();
      vm.choose('all');
      expect(vm.selected()).toBeUndefined();
      expect(s.visits).toEqual([{ path: '/notes?status=all', replace: true }]);
    });
  });
});
