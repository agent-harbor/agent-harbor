/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The ViewModel of `/notes`, the list of rough notes (specs/WebUI-PRD.md
 * WNOTES-AREQ1; Communication-Channels.md § Rough Notes; WTA-AREQ3). It reads
 * the notes of the chosen status, oldest first as the route returns them, and
 * turns each into the lines the page shows; it deletes a note after one
 * confirmation.
 *
 * The page is a browse page (WNOTES-AREQ1, "A browse page"): it is built on
 * {@link createBrowseShellVM}, as the inbox page and the workspace index are,
 * so it has their shell (sidebars, search box, menu) and their card list's
 * focus and keys (`card-list-keys.ts`). The focused note is kept in the URL
 * as `?note=<id>` beside `?status=`; every change of either replaces the
 * history entry (a view of one page, not a step back). The focused note is
 * what the right sidebar ("Contents") shows in full.
 */

import { createMemo, createSignal, type Accessor } from 'solid-js';

import { format, t, tn, type Msg } from '@agent-harbor/webui-shared/l10n';

import {
  createBrowseShellVM,
  type BrowseShellServices,
} from '../../components/browse-page/browse-shell-vm';
import {
  cardListKey,
  moveSelection,
  type KeyOutcome,
} from '../../components/browse-page/card-list-keys';
import { formatRelativeAge } from '../../lib/chat-history-time';
import {
  parseNoteStatus,
  type NoteDraft,
  type NoteStatus,
  type NotesApi,
} from '../../lib/notes/notes-api';
import { pageInFocus } from './new-note-page-vm';

/**
 * What the page needs from the world: the notes routes, the clock, and the
 * browse page's shell (navigation, the left sidebar, the search box, the
 * menu). `live-services.ts` has the live ones, `stand-ins/notes.ts` the
 * stand-in ones.
 */
export interface NotesPageServices extends BrowseShellServices {
  api: NotesApi;
  /** This browser's now (ms). */
  now(): number;
}

export interface NotesPageOptions {
  /** The status in the URL (`?status=`); anything unknown reads as Unreviewed. */
  status?: string | undefined;
  /** The focused note's id, from `?note=`. */
  note: Accessor<string | undefined>;
  /** The sidebars shown at first (a story's starting point); default both, none on a phone. */
  sidebars?: { left?: boolean; right?: boolean };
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

const EMPTY: Record<NoteStatus, Msg> = {
  unreviewed: t`No unreviewed notes`,
  reviewed: t`No reviewed notes`,
  all: t`No notes`,
};

/**
 * The Notes page's path with its status and focused note. The default status
 * (Unreviewed) is left out, so the plain `/notes` stays the page's address.
 */
export function notesPageHref(status: NoteStatus, note: string | undefined): string {
  const query = new URLSearchParams({
    ...(status !== 'unreviewed' ? { status } : {}),
    ...(note ? { note } : {}),
  }).toString();
  return `/notes${query ? `?${query}` : ''}`;
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Whether two lists of keys are the same keys in the same order. */
const sameKeys = (left: readonly string[], right: readonly string[]) =>
  left.length === right.length && left.every((key, index) => right[index] === key);

export function createNotesPageVM(services: NotesPageServices, opts: NotesPageOptions) {
  const shell = createBrowseShellVM(services, opts.sidebars ? { sidebars: opts.sidebars } : {});
  const [status, setStatus] = createSignal<NoteStatus>(parseNoteStatus(opts.status));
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
    const count = draft.redactions ?? 0;
    return {
      id: draft.id,
      age:
        age === format(t({ ctx: 'relative age' })`now`) || age === ''
          ? age
          : format(t({ comment: 'age is a short relative age such as 5m or 2d' })`${age} ago`),
      capturedAt: draft.captured_at,
      surface: draft.surface,
      context: pageInFocus(draft.context ?? undefined) ?? null,
      transcript: draft.transcript,
      failure: draft.transcript === null ? (draft.transcription_error ?? '') : null,
      redactions:
        count > 0
          ? format(tn('{$count} secret removed', '{$count} secrets removed', { count }))
          : null,
      audioUrl: draft.audio_kept ? services.api.audioUrl(draft.id) : null,
    };
  }

  // Rebuilt only when the list changes, so the page keeps each note's element
  // while a delete is asked about or fails.
  const rows = createMemo(() => drafts().map(row));
  // The same array unless notes come or go, so the card list does not re-run
  // its reveal (which would scroll back to the focused card).
  const keys = createMemo(() => rows().map(n => n.id), [], { equals: sameKeys });
  const rowFor = (id: string) => rows().find(n => n.id === id);

  /** Focuses a note (or none), keeping the status, by replacing the URL. */
  const select = (id: string | undefined) =>
    services.navigate(notesPageHref(status(), id), { replace: true });
  const move = (delta: number) => {
    const next = moveSelection(keys(), opts.note(), delta);
    if (next !== undefined && next !== opts.note()) select(next);
  };
  /** A click on a card: focus it and show it in the right sidebar. */
  const open = (id: string) => {
    if (id !== opts.note()) select(id);
    shell.showContents();
  };

  const onKey = (key: string, typing: boolean, columns = 1): KeyOutcome =>
    cardListKey(key, typing, columns, {
      move,
      // Enter moves the keyboard into the focused note's controls.
      open: () => (rowFor(opts.note() ?? '') ? 'focus-card' : false),
      clear: () => {
        if (!opts.note()) return false;
        select(undefined);
        return true;
      },
    }) ?? null;

  void load();

  return {
    ...shell,
    status,
    /** A new status: reload, and put it in the URL; the focus is the old list's, so it clears. */
    choose(next: NoteStatus) {
      if (next === status()) return;
      setStatus(next);
      setConfirming(null);
      services.navigate(notesPageHref(next, undefined), { replace: true });
      void load();
    },
    state,
    loadError,
    reload: () => void load(),
    notes: rows,
    keys,
    rowFor,
    /** What the page says when the choice holds no notes. */
    emptyText: () => format(EMPTY[status()]),

    /** The focused note's id (`?note=`). */
    selected: opts.note,
    /** The focused note, when the list holds it; the right sidebar shows it in full. */
    focused: (): NoteRow | null => {
      const id = opts.note();
      return id ? (rowFor(id) ?? null) : null;
    },
    select,
    move,
    open,
    onKey,

    /** The note whose delete awaits confirmation, or null. */
    confirming,
    /** Why the last delete of this note failed, or null. */
    deleteError: (id: string): string | null => deleteErrors()[id] ?? null,
    askDelete(id: string) {
      setDeleteErrors(({ [id]: _old, ...rest }) => rest);
      setConfirming(id);
    },
    cancelDelete: () => setConfirming(null),
    /**
     * Deletes the note asked about. A deleted focused note hands the focus to
     * the note after it (the one before it when it was the last), so j / k
     * and the right sidebar carry on from where the reader was.
     */
    async confirmDelete() {
      const id = confirming();
      if (id === null) return;
      setConfirming(null);
      try {
        await services.api.remove(id);
        const before = keys();
        const at = before.indexOf(id);
        setDrafts(list => list.filter(n => n.id !== id));
        if (opts.note() === id) {
          const after = keys();
          select(after[at] ?? after[at - 1]);
        }
      } catch (error) {
        setDeleteErrors(errors => ({ ...errors, [id]: message(error) }));
      }
    },
  };
}

export type NotesPageVM = ReturnType<typeof createNotesPageVM>;
