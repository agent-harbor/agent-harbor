/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The client of the hub's note-draft routes that the Notes page reads
 * (specs/REST-Service/API.md, the voice notes routes; specs/WebUI-PRD.md
 * WNOTES-AREQ1): the list of a status, a note's audio, and delete. The upload
 * lives with the phone's queue (`note-queue.ts`).
 */

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { NOTES_ROUTE } from './note-queue';

/** The statuses `GET /api/v1/voice/notes?status=` takes. */
export const NOTE_STATUSES = ['unreviewed', 'reviewed', 'all'] as const;
export type NoteStatus = (typeof NOTE_STATUSES)[number];

/** A status from a URL; anything the route does not know reads as the default. */
export function parseNoteStatus(value: string | undefined): NoteStatus {
  return (NOTE_STATUSES as readonly string[]).includes(value ?? '')
    ? (value as NoteStatus)
    : 'unreviewed';
}

/** A note draft as the list route returns it. */
export interface NoteDraft {
  id: string;
  captured_at: string;
  received_at?: string;
  surface: string;
  /** The page in focus when the note was captured, if any. */
  context?: string | null;
  /** The redacted transcript; null when transcription failed. */
  transcript: string | null;
  transcription_error?: string | null;
  /** How many secrets redaction removed. */
  redactions?: number;
  status: string;
  /** Whether the audio is still kept (it is deleted after `retention_days`). */
  audio_kept: boolean;
}

export interface NotesApi {
  list(status: NoteStatus): Promise<NoteDraft[]>;
  /** Deletes a note and its audio; a note already gone counts as deleted. */
  remove(id: string): Promise<void>;
  /** The note's audio route, for an `<audio>` element; nothing is fetched. */
  audioUrl(id: string): string;
}

export interface NotesApiOptions {
  fetch?: typeof fetch;
  /** The hub's origin; empty for the page's own. */
  baseUrl?: string;
}

export function createNotesApi(options: NotesApiOptions = {}): NotesApi {
  const doFetch = options.fetch ?? globalThis.fetch.bind(globalThis);
  const base = `${options.baseUrl ?? ''}${NOTES_ROUTE}`;
  const request = (url: string, method = 'GET') =>
    doFetch(url, {
      method,
      credentials: 'same-origin',
      headers: { 'X-AH-Requested-With': 'webui' },
    });
  const noteUrl = (id: string) => `${base}/${encodeURIComponent(id)}`;

  return {
    async list(status) {
      const response = await request(`${base}?status=${status}`);
      // The page shows these after "Could not read the notes:".
      const code = response.status;
      if (!response.ok) {
        throw new Error(
          format(
            t({ comment: 'code is an HTTP status code such as 500' })`the notes: HTTP ${code}`,
          ),
        );
      }
      const body = (await response.json()) as { notes?: unknown };
      if (!Array.isArray(body.notes)) {
        throw new Error(format(t`the notes: the answer has no notes list`));
      }
      return body.notes as NoteDraft[];
    },
    async remove(id) {
      const response = await request(noteUrl(id), 'DELETE');
      // Deleted meanwhile (another tab, the phone): the outcome the user asked for.
      if (response.status === 404) return;
      // The page shows this after "Could not delete this note:".
      const code = response.status;
      if (!response.ok) {
        throw new Error(
          format(t({ comment: 'code is an HTTP status code such as 500' })`the note: HTTP ${code}`),
        );
      }
    },
    audioUrl: id => `${noteUrl(id)}/audio`,
  };
}
