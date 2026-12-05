/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the rough-note upload queue (specs/Phone-PWA.md § Voice
 * Notes on the Phone).
 *
 * Mock justification:
 * - The store is an in-memory NoteStore. jsdom has no IndexedDB, and adding a
 *   fake-IndexedDB package would change the WebUI's pinned dependency set; the
 *   real IndexedDB store is exercised in real browsers by the phone-pwa
 *   Playwright suite (PHN-M4's note capture e2e).
 * - fetch is a recorder that answers each request with a chosen status. What
 *   is under test is the queue's decision per answer (delete, retry, keep as
 *   refused) and the exact request it sends; the hub's notes route is tested
 *   against the real server with the route itself.
 */

import { describe, expect, it } from 'vitest';

import {
  NOTES_ROUTE,
  uploadForBackgroundSync,
  uploadPendingNotes,
  type NoteStore,
  type PendingNote,
} from '../note-queue';

function memoryStore(initial: PendingNote[] = []): NoteStore & { notes: Map<string, PendingNote> } {
  const notes = new Map(initial.map(n => [n.id, n]));
  return {
    notes,
    async put(note) {
      notes.set(note.id, note);
    },
    async list() {
      return [...notes.values()].sort((a, b) => a.capturedAt.localeCompare(b.capturedAt));
    },
    async remove(id) {
      notes.delete(id);
    },
  };
}

function note(id: string, capturedAt: string): PendingNote {
  return {
    id,
    capturedAt,
    surface: 'phone-shortcut',
    wav: new Uint8Array([82, 73, 70, 70]),
    attempts: 0,
  };
}

function recordingFetch(answer: (n: number) => number | Error) {
  const calls: { url: string; init: RequestInit }[] = [];
  const fetchFn = (async (url: string, init: RequestInit) => {
    calls.push({ url, init });
    const result = answer(calls.length);
    if (result instanceof Error) throw result;
    return new Response(null, { status: result });
  }) as unknown as typeof fetch;
  return { calls, fetchFn };
}

describe('uploadPendingNotes', () => {
  it('sends each note, oldest first, as the notes route expects', async () => {
    const store = memoryStore([
      note('b', '2026-11-27T10:01:00Z'),
      note('a', '2026-11-27T10:00:00Z'),
    ]);
    const { calls, fetchFn } = recordingFetch(() => 201);
    await uploadPendingNotes(store, { fetch: fetchFn, baseUrl: 'https://hub.example' });
    expect(calls.map(c => (c.init.headers as Record<string, string>)['X-AH-Note-Id'])).toEqual([
      'a',
      'b',
    ]);
    const first = calls[0]!;
    expect(first.url).toBe(`https://hub.example${NOTES_ROUTE}`);
    expect(first.init.method).toBe('POST');
    expect(first.init.credentials).toBe('same-origin');
    expect(first.init.headers).toEqual({
      'Content-Type': 'audio/wav',
      'X-AH-Note-Id': 'a',
      'X-AH-Captured-At': '2026-11-27T10:00:00Z',
      'X-AH-Surface': 'phone-shortcut',
      'X-AH-Requested-With': 'webui',
    });
    expect(first.init.body).toBeInstanceOf(Blob);
    expect((first.init.body as Blob).type).toBe('audio/wav');
  });

  it('sends the page in focus, when the note has one, and nothing otherwise', async () => {
    const store = memoryStore([
      { ...note('a', '2026-11-27T10:00:00Z'), context: '/tasks/42' },
      note('b', '2026-11-27T10:01:00Z'),
    ]);
    const { calls, fetchFn } = recordingFetch(() => 201);
    await uploadPendingNotes(store, { fetch: fetchFn });
    const headers = calls.map(c => c.init.headers as Record<string, string>);
    expect(headers[0]!['X-AH-Note-Context']).toBe('/tasks/42');
    expect('X-AH-Note-Context' in headers[1]!).toBe(false);
  });

  it('deletes a note from the phone only after the hub acknowledges it', async () => {
    const store = memoryStore([note('a', '2026-11-27T10:00:00Z')]);
    const { fetchFn } = recordingFetch(() => 201);
    const summary = await uploadPendingNotes(store, { fetch: fetchFn });
    expect(summary).toEqual({ uploaded: ['a'], retained: [], refused: [] });
    expect(store.notes.size).toBe(0);
  });

  it('treats a repeated upload the hub already has (200) as acknowledged', async () => {
    const store = memoryStore([note('a', '2026-11-27T10:00:00Z')]);
    const { fetchFn } = recordingFetch(() => 200);
    expect((await uploadPendingNotes(store, { fetch: fetchFn })).uploaded).toEqual(['a']);
    expect(store.notes.size).toBe(0);
  });

  it('keeps a note offline, counting the attempt, and uploads it on the next pass', async () => {
    const store = memoryStore([note('a', '2026-11-27T10:00:00Z')]);
    const offline = recordingFetch(() => new TypeError('Failed to fetch'));
    expect(await uploadPendingNotes(store, { fetch: offline.fetchFn })).toEqual({
      uploaded: [],
      retained: ['a'],
      refused: [],
    });
    expect(store.notes.get('a')).toMatchObject({ attempts: 1, refused: false });
    expect(store.notes.get('a')?.lastError).toContain('Failed to fetch');

    const online = recordingFetch(() => 201);
    expect((await uploadPendingNotes(store, { fetch: online.fetchFn })).uploaded).toEqual(['a']);
    expect(store.notes.size).toBe(0);
  });

  it('keeps a note through server errors and rate limits for a retry', async () => {
    for (const status of [500, 503, 429, 408]) {
      const store = memoryStore([note('a', '2026-11-27T10:00:00Z')]);
      const { fetchFn } = recordingFetch(() => status);
      const summary = await uploadPendingNotes(store, { fetch: fetchFn });
      expect(summary.retained, String(status)).toEqual(['a']);
      expect(store.notes.get('a')?.refused, String(status)).toBe(false);
    }
  });

  it('keeps a refused note, marked, instead of dropping it', async () => {
    for (const status of [400, 401, 403, 413]) {
      const store = memoryStore([note('a', '2026-11-27T10:00:00Z')]);
      const { fetchFn } = recordingFetch(() => status);
      const summary = await uploadPendingNotes(store, { fetch: fetchFn });
      expect(summary.refused, String(status)).toEqual(['a']);
      expect(store.notes.get('a'), String(status)).toMatchObject({
        refused: true,
        lastError: `HTTP ${status}`,
      });
    }
  });

  it('carries on past one failing note', async () => {
    const store = memoryStore([
      note('a', '2026-11-27T10:00:00Z'),
      note('b', '2026-11-27T10:01:00Z'),
    ]);
    const { fetchFn } = recordingFetch(n => (n === 1 ? 503 : 201));
    expect(await uploadPendingNotes(store, { fetch: fetchFn })).toEqual({
      uploaded: ['b'],
      retained: ['a'],
      refused: [],
    });
  });
});

describe("uploadForBackgroundSync (the worker's pass)", () => {
  it('resolves when every note is acknowledged', async () => {
    const store = memoryStore([note('a', '2026-11-27T10:00:00Z')]);
    const { fetchFn } = recordingFetch(() => 201);
    await expect(uploadForBackgroundSync(store, { fetch: fetchFn })).resolves.toMatchObject({
      uploaded: ['a'],
    });
    expect(store.notes.size).toBe(0);
  });

  it('rejects while a note is kept for a retry, so the browser syncs again later', async () => {
    const store = memoryStore([note('a', '2026-11-27T10:00:00Z')]);
    const { fetchFn } = recordingFetch(() => new Error('offline'));
    await expect(uploadForBackgroundSync(store, { fetch: fetchFn })).rejects.toThrow('1 note');
    expect(store.notes.has('a')).toBe(true);
  });

  it('resolves for a refused note: retrying the same request cannot help', async () => {
    const store = memoryStore([note('a', '2026-11-27T10:00:00Z')]);
    const { fetchFn } = recordingFetch(() => 400);
    await expect(uploadForBackgroundSync(store, { fetch: fetchFn })).resolves.toMatchObject({
      refused: ['a'],
    });
    expect(store.notes.get('a')?.refused).toBe(true);
  });
});
