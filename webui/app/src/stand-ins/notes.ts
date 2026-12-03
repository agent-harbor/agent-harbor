/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `/notes/new` page's stand-in services (WTA-AREQ10): no microphone (a
 * story that records says the microphone could not be opened), a note queue
 * in memory, no network, a fixed clock.
 */

import type { NoteStore, PendingNote } from '../lib/notes/note-queue';
import type { NewNotePageServices } from '../pages/notes/new-note-page-vm';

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
