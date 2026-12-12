/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The notes pages' stand-in services (WTA-AREQ10), with no network and a
 * fixed clock: for `/notes/new`, no microphone (a story that records says the
 * microphone could not be opened) and a note queue in memory; for `/notes`, a
 * list of note drafts in memory that delete removes from, and the browse
 * page's shell over the stand-in sidebar (the fixture home API's tree).
 */

import type { NoteStore, PendingNote } from '../lib/notes/note-queue';
import type { NoteDraft, NoteStatus } from '../lib/notes/notes-api';
import type { NewNotePageServices } from '../pages/notes/new-note-page-vm';
import type { NotesPageServices } from '../pages/notes/notes-page-vm';
import { createFixtureHomeApi } from './home';
import { createStandInWorkspaceSidebarServices } from './sidebar';

export function createStandInNotesServices(
  options: { waiting?: number; persisted?: boolean } = {},
): NewNotePageServices {
  const notes = new Map<string, PendingNote>();
  for (let i = 0; i < (options.waiting ?? 0); i += 1) {
    notes.set(`waiting-${i}`, {
      id: `waiting-${i}`,
      capturedAt: '2026-12-01T10:00:00Z',
      surface: 'phone-app',
      wav: new Uint8Array(0),
      attempts: 1,
    });
  }
  const store: NoteStore = {
    put: async note => void notes.set(note.id, note),
    list: async () => [...notes.values()],
    remove: async id => void notes.delete(id),
  };
  return {
    startCapture: () => Promise.reject(new Error('The stand-in has no microphone.')),
    store,
    upload: async () => undefined,
    uploadFrom: async () => undefined,
    ensurePersistence: async () => options.persisted ?? true,
    now: () => Date.parse('2026-12-01T10:00:00Z'),
    newId: () => 'stand-in-note',
    every: () => () => undefined,
  };
}

/** The stand-in clock of the notes list: noon, 4 December 2026. */
const LIST_NOW = Date.parse('2026-12-04T12:00:00Z');

/** Note drafts that show each of the list's cases (WNOTES-AREQ1). */
export const STAND_IN_NOTE_DRAFTS: NoteDraft[] = [
  {
    id: 'note-1',
    captured_at: '2026-12-04T08:10:00Z',
    surface: 'phone-app',
    context: null,
    transcript: 'Ask the hub team whether the nightly backup still skips the media folder.',
    redactions: 0,
    status: 'unreviewed',
    audio_kept: true,
  },
  {
    id: 'note-2',
    captured_at: '2026-12-04T10:42:00Z',
    surface: 'webui',
    context: '/tasks/stand-in-task',
    transcript: 'The login token for staging is [redacted]; rotate it before Friday.',
    redactions: 1,
    status: 'unreviewed',
    audio_kept: true,
  },
  {
    id: 'note-3',
    captured_at: '2026-12-04T11:56:00Z',
    surface: 'phone-app',
    context: null,
    transcript: null,
    transcription_error: 'the transcription service did not answer',
    redactions: 0,
    status: 'unreviewed',
    audio_kept: true,
  },
  {
    id: 'note-4',
    captured_at: '2026-10-20T17:30:00Z',
    surface: 'cli',
    context: null,
    transcript: 'Look into why the docs build takes four minutes on a cold cache.',
    redactions: 0,
    status: 'reviewed',
    audio_kept: false,
  },
];

export interface StandInNotesListOptions {
  /** Replaces the drafts above. */
  notes?: NoteDraft[];
  /** Every read fails. */
  failList?: boolean;
  /** Every delete fails. */
  failDelete?: boolean;
  /** Navigation (a story's or a test's router); default: nowhere. */
  navigate?: NotesPageServices['navigate'];
  /** The left sidebar; default: the stand-in sidebar over the fixture home API, read once. */
  sidebar?: NotesPageServices['sidebar'];
}

/** The `/notes` page's stand-in services. */
export function createStandInNotesListServices(
  options: StandInNotesListOptions = {},
): NotesPageServices {
  const navigate: NotesPageServices['navigate'] = options.navigate ?? (() => undefined);
  const drafts = [...(options.notes ?? STAND_IN_NOTE_DRAFTS)];
  const of = (status: NoteStatus) =>
    status === 'all' ? drafts : drafts.filter(n => n.status === status);
  return {
    api: {
      list: async status => {
        if (options.failList) throw new Error('the notes: HTTP 503');
        return [...of(status)];
      },
      remove: async id => {
        if (options.failDelete) throw new Error('the note: HTTP 500');
        const i = drafts.findIndex(n => n.id === id);
        if (i >= 0) drafts.splice(i, 1);
      },
      // No audio is served: the player shows and plays nothing.
      audioUrl: () => 'data:audio/wav;base64,',
    },
    now: () => LIST_NOW,
    navigate,
    sidebar:
      options.sidebar ??
      createStandInWorkspaceSidebarServices({
        tree: createFixtureHomeApi(),
        navigate: path => navigate(path),
        pollMs: 0,
      }),
  };
}
