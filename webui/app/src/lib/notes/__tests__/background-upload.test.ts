/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for asking the service worker to upload queued notes later
 * (specs/Phone-PWA.md § The Service Worker, § Voice Notes on the Phone).
 *
 * Mock justification: the window is a hand-written double of the service
 * worker container and its registration's `sync` manager; jsdom has neither.
 * That a real worker uploads on the sync is phn_m1_worker_note_upload_e2e.
 */

import { describe, expect, it, vi } from 'vitest';

import {
  requestBackgroundUpload,
  uploadNowOrLater,
  type BackgroundUploadHost,
} from '../background-upload';
import { NOTES_SYNC_TAG, type NoteStore, type PendingNote } from '../note-queue';

function host(sync: { register(tag: string): Promise<void> } | undefined, ready = true) {
  const value: BackgroundUploadHost = {
    navigator: {
      serviceWorker: ready ? { ready: Promise.resolve({ ...(sync ? { sync } : {}) }) } : undefined,
    },
  };
  return value;
}

describe('requestBackgroundUpload', () => {
  it('registers the notes sync with the worker', async () => {
    const register = vi.fn(async () => undefined);
    await expect(requestBackgroundUpload(host({ register }))).resolves.toBe('registered');
    expect(register).toHaveBeenCalledWith(NOTES_SYNC_TAG);
  });

  it('is unsupported without Background Sync (iOS) or without a worker', async () => {
    await expect(requestBackgroundUpload(host(undefined))).resolves.toBe('unsupported');
    await expect(requestBackgroundUpload(host(undefined, false))).resolves.toBe('unsupported');
  });

  it('reports a refused registration without throwing', async () => {
    const register = vi.fn(async () => {
      throw new Error('NotAllowedError');
    });
    await expect(requestBackgroundUpload(host({ register }))).resolves.toBe('failed');
  });
});

function storeWith(...ids: string[]): NoteStore & { notes: Map<string, PendingNote> } {
  const notes = new Map<string, PendingNote>(
    ids.map(id => [
      id,
      {
        id,
        capturedAt: '2026-12-01T10:00:00Z',
        surface: 'phone-app',
        wav: new Uint8Array(4),
        attempts: 0,
      },
    ]),
  );
  return {
    notes,
    put: async note => void notes.set(note.id, note),
    list: async () => [...notes.values()],
    remove: async id => void notes.delete(id),
  };
}

describe('uploadNowOrLater', () => {
  it('uploads now and asks for nothing more when the hub acknowledges', async () => {
    const register = vi.fn(async () => undefined);
    const store = storeWith('a');
    const fetch = vi.fn(async () => new Response('{}', { status: 201 }));
    await uploadNowOrLater(store, { fetch }, host({ register }));
    expect(store.notes.size).toBe(0);
    expect(register).not.toHaveBeenCalled();
  });

  it('asks the worker to retry when a note stays on the phone', async () => {
    const register = vi.fn(async () => undefined);
    const store = storeWith('a');
    const fetch = vi.fn(async () => {
      throw new TypeError('Failed to fetch');
    });
    await uploadNowOrLater(store, { fetch }, host({ register }));
    expect(store.notes.has('a')).toBe(true);
    expect(register).toHaveBeenCalledWith(NOTES_SYNC_TAG);
  });
});
