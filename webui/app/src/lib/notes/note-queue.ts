/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The phone's rough-note upload queue (specs/Phone-PWA.md § Voice Notes on the
 * Phone; specs/Communication-Channels.md § Rough Notes).
 *
 * A note recorded on the phone is put in the queue first and uploaded from
 * there, so "a note is never lost by closing the app": it stays in the
 * browser's storage (IndexedDB) until the hub acknowledges it, and only then
 * is the phone's copy deleted. Offline, or when the hub fails, the note stays
 * and is retried on the next upload pass (the page's `online` event, the next
 * launch, or the service worker).
 *
 * The upload is `POST /api/v1/voice/notes` (specs/REST-Service/API.md § Voice
 * Input, TTS, and Calls): the WAV as the body, the client's note id in
 * `X-AH-Note-Id` so a repeated upload returns the existing note instead of a
 * duplicate, and the capture time and surface in their headers. It carries the
 * WebUI's cookie and the `X-AH-Requested-With: webui` header every
 * cookie-authenticated write needs.
 */

import { format, t } from '@agent-harbor/webui-shared/l10n';

/** A note waiting on the phone for the hub's acknowledgement. */
export interface PendingNote {
  /** The client's UUID; the hub's idempotency key (`X-AH-Note-Id`). */
  id: string;
  /** ISO 8601 time the recording started. */
  capturedAt: string;
  /** Where it was captured, e.g. `phone-shortcut` or `phone-app`. */
  surface: string;
  /** The page in focus when it was captured (a same-origin path), when there was one. */
  context?: string;
  /** The recording, as 16-bit mono PCM WAV. */
  wav: Uint8Array;
  /** Upload attempts so far. */
  attempts: number;
  /** Why the last attempt did not succeed, when it did not. */
  lastError?: string;
  /** True once the hub refused the note outright (it is kept, never dropped). */
  refused?: boolean;
}

/** Where pending notes live. The browser's is IndexedDB. */
export interface NoteStore {
  put(note: PendingNote): Promise<void>;
  /** All pending notes, oldest first. */
  list(): Promise<PendingNote[]>;
  remove(id: string): Promise<void>;
}

/** The route that receives a note. */
export const NOTES_ROUTE = '/api/v1/voice/notes';

/** The Background Sync tag the page registers and the worker answers (`background-upload.ts`). */
export const NOTES_SYNC_TAG = 'ah-notes-upload';

const DB_NAME = 'ah-voice-notes';
const STORE_NAME = 'pending';

function request<T>(req: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error ?? new Error('IndexedDB request failed'));
  });
}

/**
 * The browser's store: one IndexedDB object store keyed by the note id.
 * IndexedDB is per origin and survives closing the app, which is what the
 * spec's "never lost" needs (https://www.w3.org/TR/IndexedDB/).
 */
export function createIndexedDbNoteStore(
  factory: IDBFactory | undefined = globalThis.indexedDB,
): NoteStore {
  if (!factory) {
    throw new Error(format(t`IndexedDB is unavailable; notes cannot be kept offline`));
  }
  let opening: Promise<IDBDatabase> | undefined;
  const db = () => {
    opening ??= new Promise((resolve, reject) => {
      const open = factory.open(DB_NAME, 1);
      open.onupgradeneeded = () => {
        if (!open.result.objectStoreNames.contains(STORE_NAME)) {
          open.result.createObjectStore(STORE_NAME, { keyPath: 'id' });
        }
      };
      open.onsuccess = () => resolve(open.result);
      // The fallback errors below reach the capture page's "not saved" notice.
      open.onerror = () => reject(open.error ?? new Error(format(t`IndexedDB open failed`)));
    });
    return opening;
  };
  const tx = async (mode: IDBTransactionMode) =>
    (await db()).transaction(STORE_NAME, mode).objectStore(STORE_NAME);
  /**
   * Run a write and resolve once its transaction has committed, not merely
   * once the request succeeded: only then is the note durable
   * (https://www.w3.org/TR/IndexedDB/#transaction-lifetime). A failed write
   * (a full quota, a storage error) rejects.
   */
  const write = async (op: (store: IDBObjectStore) => IDBRequest) => {
    const store = await tx('readwrite');
    const committed = new Promise<void>((resolve, reject) => {
      store.transaction.oncomplete = () => resolve();
      store.transaction.onerror = () =>
        reject(store.transaction.error ?? new Error(format(t`IndexedDB write failed`)));
      store.transaction.onabort = () =>
        reject(store.transaction.error ?? new Error(format(t`IndexedDB write aborted`)));
    });
    op(store);
    await committed;
  };
  return {
    async put(note) {
      await write(store => store.put(note));
    },
    async list() {
      const all = (await request((await tx('readonly')).getAll())) as PendingNote[];
      return all.sort((a, b) => a.capturedAt.localeCompare(b.capturedAt));
    },
    async remove(id) {
      await write(store => store.delete(id));
    },
  };
}

export interface UploadOptions {
  fetch?: typeof fetch;
  /** The hub's origin; empty for the page's own origin. */
  baseUrl?: string;
}

export interface UploadSummary {
  /** Acknowledged by the hub and deleted from the phone. */
  uploaded: string[];
  /** Kept for a retry: offline, a timeout, or a server error. */
  retained: string[];
  /** Kept and marked: the hub refused them (shown to the user, never dropped). */
  refused: string[];
}

/** Statuses after which the same request may succeed later. */
function isRetryable(status: number): boolean {
  return status === 408 || status === 425 || status === 429 || status >= 500;
}

/**
 * Upload every pending note once, oldest first. A note is deleted from the
 * phone only after a 2xx; anything else keeps it. Never throws for a note's
 * failure: the summary says what happened to each.
 */
export async function uploadPendingNotes(
  store: NoteStore,
  options: UploadOptions = {},
): Promise<UploadSummary> {
  const doFetch = options.fetch ?? globalThis.fetch.bind(globalThis);
  const summary: UploadSummary = { uploaded: [], retained: [], refused: [] };
  for (const note of await store.list()) {
    let outcome: { ok: true } | { ok: false; error: string; refused: boolean };
    try {
      const response = await doFetch(`${options.baseUrl ?? ''}${NOTES_ROUTE}`, {
        method: 'POST',
        credentials: 'same-origin',
        headers: {
          'Content-Type': 'audio/wav',
          'X-AH-Note-Id': note.id,
          'X-AH-Captured-At': note.capturedAt,
          'X-AH-Surface': note.surface,
          ...(note.context ? { 'X-AH-Note-Context': note.context } : {}),
          'X-AH-Requested-With': 'webui',
        },
        // A copy backed by a plain ArrayBuffer: IndexedDB may hand back a view
        // over any ArrayBufferLike, which Blob does not accept.
        body: new Blob([new Uint8Array(note.wav)], { type: 'audio/wav' }),
      });
      outcome = response.ok
        ? { ok: true }
        : {
            ok: false,
            error: `HTTP ${response.status}`,
            refused: !isRetryable(response.status),
          };
    } catch (error) {
      outcome = { ok: false, error: String(error), refused: false };
    }
    if (outcome.ok) {
      await store.remove(note.id);
      summary.uploaded.push(note.id);
    } else {
      await store.put({
        ...note,
        attempts: note.attempts + 1,
        lastError: outcome.error,
        refused: outcome.refused,
      });
      (outcome.refused ? summary.refused : summary.retained).push(note.id);
    }
  }
  return summary;
}

/**
 * The service worker's pass on a Background Sync: upload the queue, and reject
 * while any note is kept for a retry, which makes the browser fire the sync
 * again later (https://wicg.github.io/background-sync/spec/#fire-a-sync-event).
 * A refused note does not reject: the same request would be refused again; it
 * stays queued and marked, and the next launch or upload pass tries it.
 */
export async function uploadForBackgroundSync(
  store: NoteStore,
  options: UploadOptions = {},
): Promise<UploadSummary> {
  const summary = await uploadPendingNotes(store, options);
  if (summary.retained.length > 0) {
    throw new Error(`${summary.retained.length} note(s) kept on the phone for a retry`);
  }
  return summary;
}
