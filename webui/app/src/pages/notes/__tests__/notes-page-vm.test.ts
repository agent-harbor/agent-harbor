/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests of the Notes page's ViewModel (specs/WebUI-PRD.md WNOTES-AREQ1): the
 * status choice kept in the URL, each note's lines, the empty and failed
 * states, and delete with its confirmation and failure.
 *
 * Mock justification: the notes API is an in-memory stand-in (WTA-AREQ4,
 * services only); the real routes are exercised by the phone e2e suite.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it } from 'vitest';

import type { NoteDraft, NoteStatus, NotesApi } from '../../../lib/notes/notes-api';
import { createNotesPageVM, type NotesPageServices } from '../notes-page-vm';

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
  const statusParams: NoteStatus[] = [];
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
  const value: NotesPageServices = {
    api,
    now: () => NOW,
    setStatusParam: status => void statusParams.push(status),
  };
  return { value, calls, statusParams };
}

function withVM<T>(
  svc: NotesPageServices,
  status: string | undefined,
  fn: (vm: ReturnType<typeof createNotesPageVM>) => Promise<T>,
) {
  return createRoot(async dispose => {
    try {
      return await fn(createNotesPageVM(svc, { status }));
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
    await withVM(s.value, undefined, async vm => {
      expect(vm.state()).toBe('loading');
      await settle();
      expect(s.calls).toEqual(['list unreviewed']);
      expect(vm.status()).toBe('unreviewed');
      expect(vm.state()).toBe('ready');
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
    await withVM(s.value, undefined, async vm => {
      await settle();
      expect(vm.notes().map(n => n.context)).toEqual([null, null]);
    });
  });

  it('says why a transcription failed even without a reason', async () => {
    const s = services({ unreviewed: [note({ transcript: null, transcription_error: null })] });
    await withVM(s.value, undefined, async vm => {
      await settle();
      expect(vm.notes()[0]!.failure).toBe('');
    });
  });

  it('opens on the status in the URL, and a new choice reloads and updates the URL', async () => {
    const s = services({ reviewed: [note({ id: 'r', status: 'reviewed' })], all: [] });
    await withVM(s.value, 'reviewed', async vm => {
      await settle();
      expect(vm.status()).toBe('reviewed');
      expect(vm.notes().map(n => n.id)).toEqual(['r']);
      vm.choose('all');
      expect(vm.state()).toBe('loading');
      await settle();
      expect(s.calls).toEqual(['list reviewed', 'list all']);
      expect(s.statusParams).toEqual(['all']);
      expect(vm.notes()).toEqual([]);
      expect(vm.emptyText()).toBe('No notes');
    });
  });

  it('ignores an unknown status in the URL', async () => {
    const s = services({ unreviewed: [] });
    await withVM(s.value, 'bogus', async vm => {
      await settle();
      expect(vm.status()).toBe('unreviewed');
      expect(vm.emptyText()).toBe('No unreviewed notes');
    });
  });

  it('names the empty choice', async () => {
    const s = services({ reviewed: [] });
    await withVM(s.value, 'reviewed', async vm => {
      await settle();
      expect(vm.emptyText()).toBe('No reviewed notes');
    });
  });

  it('says the list could not be read, and reads it again on Retry', async () => {
    const s = services({ unreviewed: [] }, { failList: true });
    await withVM(s.value, undefined, async vm => {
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
    await withVM(s.value, undefined, async vm => {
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
    });
  });

  it('keeps a note whose delete failed, and says so on it', async () => {
    const s = services({ unreviewed: [note({ id: 'a' })] }, { failDelete: true });
    await withVM(s.value, undefined, async vm => {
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
    await withVM(s.value, undefined, async vm => {
      await settle();
      await vm.confirmDelete();
      expect(s.calls).toEqual(['list unreviewed']);
    });
  });
});
