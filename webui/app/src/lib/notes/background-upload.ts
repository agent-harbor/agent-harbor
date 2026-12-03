/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Asks the service worker to upload the phone's queued notes when the network
 * returns, even if the app is closed by then (specs/Phone-PWA.md § The Service
 * Worker: "Notes: uploads queued notes when the network returns").
 *
 * This is a one-off Background Sync registration
 * (https://wicg.github.io/background-sync/spec/): the browser fires `sync`
 * with the tag at the worker once it is online, and again later while the
 * worker's upload rejects. Chromium has it; Safari has not, and there the
 * next launch uploads (`entry-client-csr.tsx`). A failure here loses nothing:
 * the notes stay queued either way.
 */

import {
  NOTES_SYNC_TAG,
  uploadPendingNotes,
  type NoteStore,
  type UploadOptions,
  type UploadSummary,
} from './note-queue';

/** What the request needs from the window; injectable for tests. */
export interface BackgroundUploadHost {
  navigator: {
    serviceWorker?:
      | { ready: Promise<{ sync?: { register(tag: string): Promise<void> } }> }
      | undefined;
  };
}

export type BackgroundUploadOutcome = 'registered' | 'unsupported' | 'failed';

export async function requestBackgroundUpload(
  host: BackgroundUploadHost = globalThis as unknown as BackgroundUploadHost,
): Promise<BackgroundUploadOutcome> {
  const container = host.navigator?.serviceWorker;
  if (!container) return 'unsupported';
  try {
    const registration = await container.ready;
    if (!registration.sync) return 'unsupported';
    await registration.sync.register(NOTES_SYNC_TAG);
    return 'registered';
  } catch {
    return 'failed';
  }
}

/**
 * Upload the queue now; if a note is kept for a retry (offline, a server
 * error), ask the worker to upload it when the network returns.
 */
export async function uploadNowOrLater(
  store: NoteStore,
  options: UploadOptions = {},
  host?: BackgroundUploadHost,
): Promise<UploadSummary> {
  const summary = await uploadPendingNotes(store, options);
  if (summary.retained.length > 0) await requestBackgroundUpload(host);
  return summary;
}
