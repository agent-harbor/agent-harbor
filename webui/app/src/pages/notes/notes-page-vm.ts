/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The ViewModel of `/notes`, the list of rough notes (specs/WebUI-PRD.md
 * WNOTES-AREQ1; Communication-Channels.md § Rough Notes; WTA-AREQ3). It reads
 * the notes of the chosen status, oldest first as the route returns them, and
 * turns each into the lines the page shows; it deletes a note after one
 * confirmation. The status is kept in the URL through the services.
 */

import { createMemo, createSignal, type Accessor } from 'solid-js';

import { formatRelativeAge } from '../../lib/chat-history-time';
import {
  parseNoteStatus,
  type NoteDraft,
  type NoteStatus,
  type NotesApi,
} from '../../lib/notes/notes-api';
import { pageInFocus } from './new-note-page-vm';

/** What the page needs from the world; `notes-services-context.tsx` has the live ones. */
export interface NotesPageServices {
  api: NotesApi;
  /** This browser's now (ms). */
  now(): number;
  /** Puts the chosen status into the page's URL (`?status=`). */
  setStatusParam(status: NoteStatus): void;
}

/** A note as the page shows it. */
export interface NoteRow {
  id: string;
  /** "5m ago", or "now". */
  age: string;
  /** The exact capture time, for the hover and screen readers. */
  capturedAt: string;
  surface: string;
  /** The page in focus, a path on this origin, or null. */
  context: string | null;
  transcript: string | null;
  /** Why transcription failed ('' with no reason given), or null when it did not. */
  failure: string | null;
  /** "1 secret removed", or null. */
  redactions: string | null;
  /** Where to play the audio while it is kept, or null. */
  audioUrl: string | null;
}

export type NotesPageState = 'loading' | 'ready' | 'error';

export interface NotesPageVM {
  status: Accessor<NoteStatus>;
  choose(status: NoteStatus): void;
  state: Accessor<NotesPageState>;
  loadError: Accessor<string | null>;
  reload(): void;
  notes: Accessor<NoteRow[]>;
  /** What the page says when the choice holds no notes. */
  emptyText: Accessor<string>;
  /** The note whose delete awaits confirmation, or null. */
  confirming: Accessor<string | null>;
  /** Why the last delete of this note failed, or null. */
  deleteError(id: string): string | null;
  askDelete(id: string): void;
  cancelDelete(): void;
  confirmDelete(): Promise<void>;
}

const EMPTY: Record<NoteStatus, string> = {
  unreviewed: 'No unreviewed notes',
  reviewed: 'No reviewed notes',
  all: 'No notes',
};

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function createNotesPageVM(
  services: NotesPageServices,
  params: { status?: string | undefined },
): NotesPageVM {
  const [status, setStatus] = createSignal<NoteStatus>(parseNoteStatus(params.status));
  const [state, setState] = createSignal<NotesPageState>('loading');
  const [loadError, setLoadError] = createSignal<string | null>(null);
  const [drafts, setDrafts] = createSignal<NoteDraft[]>([]);
  const [confirming, setConfirming] = createSignal<string | null>(null);
  const [deleteErrors, setDeleteErrors] = createSignal<Record<string, string>>({});
  // A later read wins: an older answer arriving after a new choice is dropped.
  let generation = 0;

  async function load(): Promise<void> {
    const mine = ++generation;
    setState('loading');
    setLoadError(null);
    try {
      const list = await services.api.list(status());
      if (mine !== generation) return;
      setDrafts(list);
      setDeleteErrors({});
      setState('ready');
    } catch (error) {
      if (mine !== generation) return;
      setLoadError(message(error));
      setState('error');
    }
  }

  function row(draft: NoteDraft): NoteRow {
    const age = formatRelativeAge(draft.captured_at, new Date(services.now()));
    const redactions = draft.redactions ?? 0;
    return {
      id: draft.id,
      age: age === 'now' || age === '' ? age : `${age} ago`,
      capturedAt: draft.captured_at,
      surface: draft.surface,
      context: pageInFocus(draft.context ?? undefined) ?? null,
      transcript: draft.transcript,
      failure: draft.transcript === null ? (draft.transcription_error ?? '') : null,
      redactions:
        redactions > 0 ? `${redactions} secret${redactions === 1 ? '' : 's'} removed` : null,
      audioUrl: draft.audio_kept ? services.api.audioUrl(draft.id) : null,
    };
  }

  // Rebuilt only when the list changes, so the page keeps each note's element
  // while a delete is asked about or fails.
  const rows = createMemo(() => drafts().map(row));

  void load();

  return {
    status,
    choose(next) {
      if (next === status()) return;
      setStatus(next);
      setConfirming(null);
      services.setStatusParam(next);
      void load();
    },
    state,
    loadError,
    reload: () => void load(),
    notes: rows,
    emptyText: () => EMPTY[status()],
    confirming,
    deleteError: id => deleteErrors()[id] ?? null,
    askDelete(id) {
      setDeleteErrors(({ [id]: _old, ...rest }) => rest);
      setConfirming(id);
    },
    cancelDelete: () => setConfirming(null),
    async confirmDelete() {
      const id = confirming();
      if (id === null) return;
      setConfirming(null);
      try {
        await services.api.remove(id);
        setDrafts(list => list.filter(n => n.id !== id));
      } catch (error) {
        setDeleteErrors(errors => ({ ...errors, [id]: message(error) }));
      }
    },
  };
}
