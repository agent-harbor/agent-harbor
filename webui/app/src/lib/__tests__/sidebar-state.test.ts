/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PLB-AREQ8: the sidebar state is per session, lives above the page, and is kept in
 * the browser's session storage. A fake storage stands in for `sessionStorage` (a
 * unit test has no browser); the store is otherwise the real one.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it } from 'vitest';

import {
  createSidebarStateStore,
  DEFAULT_SESSION_SIDEBAR_STATE,
  MAX_REMEMBERED_SESSIONS,
  SIDEBAR_STATE_STORAGE_KEY,
  type SidebarStateStorage,
} from '../sidebar-state';

/** An in-memory `Storage` surface. */
function fakeStorage(initial: Record<string, string> = {}): SidebarStateStorage & {
  values: Map<string, string>;
} {
  const values = new Map(Object.entries(initial));
  return {
    values,
    getItem: key => values.get(key) ?? null,
    setItem: (key, value) => {
      values.set(key, value);
    },
  };
}

/** Runs `body` under a Solid root, so the store's signals are owned. */
function inRoot<T>(body: () => T): T {
  return createRoot(body);
}

describe('sidebar state store', () => {
  it('plb_areq8_an_unseen_session_has_the_default_sidebar', () => {
    inRoot(() => {
      const store = createSidebarStateStore(fakeStorage());
      expect(store.state('session-a')).toEqual(DEFAULT_SESSION_SIDEBAR_STATE);
    });
  });

  it('plb_areq8_each_session_keeps_its_own_files_visibility', () => {
    inRoot(() => {
      const store = createSidebarStateStore(fakeStorage());
      store.update('session-a', { filesVisible: false });
      expect(store.state('session-a').filesVisible).toBe(false);
      expect(store.state('session-b').filesVisible).toBe(true);
    });
  });

  it('plb_areq8_a_rebuilt_store_keeps_what_was_saved', () => {
    // A remount of the page or a reload of the tab rebuilds the store from storage.
    const storage = fakeStorage();
    inRoot(() => createSidebarStateStore(storage).update('session-a', { filesVisible: false }));
    const rebuilt = inRoot(() => createSidebarStateStore(storage));
    expect(rebuilt.state('session-a').filesVisible).toBe(false);
    expect(storage.values.has(SIDEBAR_STATE_STORAGE_KEY)).toBe(true);
  });

  it('plb_areq8_malformed_saved_entries_are_ignored', () => {
    const storage = fakeStorage({
      [SIDEBAR_STATE_STORAGE_KEY]: JSON.stringify({
        good: { filesVisible: false },
        wrongType: { filesVisible: 'no' },
        notAnObject: 3,
      }),
    });
    inRoot(() => {
      const store = createSidebarStateStore(storage);
      expect(store.state('good').filesVisible).toBe(false);
      expect(store.state('wrongType')).toEqual(DEFAULT_SESSION_SIDEBAR_STATE);
      expect(store.state('notAnObject')).toEqual(DEFAULT_SESSION_SIDEBAR_STATE);
    });
  });

  it('plb_areq8_unparseable_storage_starts_empty_instead_of_failing', () => {
    const storage = fakeStorage({ [SIDEBAR_STATE_STORAGE_KEY]: '{not json' });
    inRoot(() => {
      const store = createSidebarStateStore(storage);
      expect(store.state('session-a')).toEqual(DEFAULT_SESSION_SIDEBAR_STATE);
    });
  });

  it('plb_areq8_the_remembered_sessions_are_bounded_and_the_oldest_goes_first', () => {
    const storage = fakeStorage();
    inRoot(() => {
      const store = createSidebarStateStore(storage);
      for (let index = 0; index <= MAX_REMEMBERED_SESSIONS; index++) {
        store.update(`session-${index}`, { filesVisible: false });
      }
      expect(Object.keys(store.entries())).toHaveLength(MAX_REMEMBERED_SESSIONS);
      expect(store.entries()['session-0']).toBeUndefined();
      expect(store.entries()[`session-${MAX_REMEMBERED_SESSIONS}`]).toBeDefined();
    });
  });

  it('plb_areq8_a_blocked_storage_only_loses_the_memory', () => {
    const blocked: SidebarStateStorage = {
      getItem: () => {
        throw new Error('blocked');
      },
      setItem: () => {
        throw new Error('blocked');
      },
    };
    inRoot(() => {
      const store = createSidebarStateStore(blocked);
      expect(() => store.update('session-a', { filesVisible: false })).not.toThrow();
      // The in-memory state still answers within this store.
      expect(store.state('session-a').filesVisible).toBe(false);
    });
  });

  it('plb_areq8_an_empty_session_key_is_not_remembered', () => {
    inRoot(() => {
      const store = createSidebarStateStore(fakeStorage());
      store.update('', { filesVisible: false });
      expect(store.entries()['']).toBeUndefined();
    });
  });
});
