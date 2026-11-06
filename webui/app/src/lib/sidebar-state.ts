/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page's sidebar state, kept above the page (PLB-AREQ8).
 *
 * The files sidebar's visibility belongs to a session, so it is keyed by session
 * id. It lives in a store owned by the
 * viewer state that the route creates, not in the page: a remount of the page
 * (its periodic self-refresh, a task switch and back) rebuilds the page's
 * ViewModel but not this store, and the store reloads what it saved on creation.
 *
 * Each write is also saved to the browser's `sessionStorage`, so a full reload of
 * the same tab keeps it too. The storage is per tab and per origin, so no other
 * viewer sees it, and a storage that is blocked or full only loses the memory.
 *
 * The store is a plain Solid signal, so a page reads it reactively.
 */

import { createSignal, type Accessor } from 'solid-js';

/** What the sidebars of one session look like. */
export interface SessionSidebarState {
  /** Whether the changes (files) sidebar is open. */
  filesVisible: boolean;
}

/** The state of a session the viewer has never shown: the sidebar open, no file. */
export const DEFAULT_SESSION_SIDEBAR_STATE: SessionSidebarState = {
  filesVisible: true,
};

/**
 * The most sessions whose sidebar state is remembered. A viewer rarely has more
 * open at once; the oldest entry goes first when the bound is reached.
 */
export const MAX_REMEMBERED_SESSIONS = 50;

/** The `sessionStorage` key of the saved sidebar state. */
export const SIDEBAR_STATE_STORAGE_KEY = 'ah.taskDetails.sidebarState';

/** The `Storage` surface used here, so tests can pass a fake. */
export type SidebarStateStorage = Pick<Storage, 'getItem' | 'setItem'>;

export interface SidebarStateStore {
  /** The state of `sessionId`, reactively. Unknown sessions get the default. */
  readonly state: (sessionId: string) => SessionSidebarState;
  /** Change some of `sessionId`'s sidebar state and save it. */
  readonly update: (sessionId: string, patch: Partial<SessionSidebarState>) => void;
  /** Every remembered session, for tests and diagnostics. */
  readonly entries: Accessor<Record<string, SessionSidebarState>>;
}

/** The browser's `sessionStorage`, or nothing where there is none or it is blocked. */
export function browserSessionStorage(): SidebarStateStorage | undefined {
  try {
    return typeof window === 'undefined' ? undefined : window.sessionStorage;
  } catch {
    // Accessing `sessionStorage` throws where site data is blocked.
    return undefined;
  }
}

/** Reads a saved entry defensively: anything that is not a well-formed state is dropped. */
function parseEntry(value: unknown): SessionSidebarState | null {
  if (typeof value !== 'object' || value === null) return null;
  const filesVisible = (value as Record<string, unknown>)['filesVisible'];
  if (typeof filesVisible !== 'boolean') return null;
  return { filesVisible };
}

/** The saved map, or an empty one when nothing valid is saved. */
function loadEntries(
  storage: SidebarStateStorage | undefined,
): Record<string, SessionSidebarState> {
  try {
    const raw = storage?.getItem(SIDEBAR_STATE_STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) return {};
    const entries: Record<string, SessionSidebarState> = {};
    for (const [sessionId, value] of Object.entries(parsed)) {
      const entry = parseEntry(value);
      if (entry) entries[sessionId] = entry;
    }
    return entries;
  } catch {
    // Malformed or unreadable storage: start from nothing rather than fail the page.
    return {};
  }
}

/** Saves the map; a storage failure only loses the memory across reloads. */
function saveEntries(
  storage: SidebarStateStorage | undefined,
  entries: Record<string, SessionSidebarState>,
): void {
  try {
    storage?.setItem(SIDEBAR_STATE_STORAGE_KEY, JSON.stringify(entries));
  } catch {
    /* a full or blocked storage is not the page's problem */
  }
}

/**
 * A store of per-session sidebar state, loaded from `storage` when created.
 * Updating a session moves it to the newest end, so the bound drops the
 * session that was touched least recently.
 */
export function createSidebarStateStore(
  storage: SidebarStateStorage | undefined = browserSessionStorage(),
): SidebarStateStore {
  const [entries, setEntries] = createSignal<Record<string, SessionSidebarState>>(
    loadEntries(storage),
  );

  const state = (sessionId: string): SessionSidebarState =>
    entries()[sessionId] ?? DEFAULT_SESSION_SIDEBAR_STATE;

  const update = (sessionId: string, patch: Partial<SessionSidebarState>): void => {
    if (!sessionId) return;
    setEntries(previous => {
      const { [sessionId]: _moved, ...rest } = previous;
      const next: Record<string, SessionSidebarState> = {
        ...rest,
        [sessionId]: { ...(previous[sessionId] ?? DEFAULT_SESSION_SIDEBAR_STATE), ...patch },
      };
      // Object keys keep insertion order, so the first keys are the least recently touched.
      const keys = Object.keys(next);
      const kept = keys.slice(Math.max(0, keys.length - MAX_REMEMBERED_SESSIONS));
      const bounded: Record<string, SessionSidebarState> = {};
      for (const key of kept) bounded[key] = next[key]!;
      saveEntries(storage, bounded);
      return bounded;
    });
  };

  return { state, update, entries };
}
