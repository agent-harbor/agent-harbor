// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tests of the search box's global shortcuts (HSS-AREQ9). No mocks: the
// registry and the matcher are pure functions over plain key events. The
// check that a key typed in another field is left alone needs a DOM; it is
// tested with the box in the app's jsdom suite (SessionSearchBox.test.tsx).

import { describe, expect, it } from 'vitest';

import {
  SEARCH_BOX_SHORTCUTS,
  matchSearchShortcut,
  searchShortcutAria,
  searchShortcutKeys,
  searchShortcutKeysBothPlatforms,
  shortcutQuery,
} from './search-shortcuts';
import { SESSION_SEARCH_SCOPE_KEYS } from './session-search-query';

const key = (
  k: string,
  mods: Partial<{ meta: boolean; ctrl: boolean; shift: boolean; alt: boolean }> = {},
) => ({
  key: k,
  metaKey: mods.meta ?? false,
  ctrlKey: mods.ctrl ?? false,
  shiftKey: mods.shift ?? false,
  altKey: mods.alt ?? false,
});

describe('search box shortcuts (HSS-AREQ9)', () => {
  it('are the two combinations of the spec table, with their scopes', () => {
    expect(SEARCH_BOX_SHORTCUTS.map(s => [searchShortcutKeysBothPlatforms(s), s.scope])).toEqual([
      ['Ctrl+K / ⌘K', null],
      ['Ctrl+Shift+K / ⌘+Shift+K', 'title'],
    ]);
  });

  it('enter only scope keys of the HSS2 catalogue', () => {
    for (const shortcut of SEARCH_BOX_SHORTCUTS) {
      if (shortcut.scope !== null) expect(SESSION_SEARCH_SCOPE_KEYS).toContain(shortcut.scope);
    }
    expect(SEARCH_BOX_SHORTCUTS.map(shortcutQuery)).toEqual([null, 'title:']);
  });

  it('match Ctrl on Linux and Windows and ⌘ on macOS, exactly', () => {
    const [all, title] = SEARCH_BOX_SHORTCUTS;
    expect(matchSearchShortcut(key('k', { ctrl: true }), false)).toBe(all);
    expect(matchSearchShortcut(key('K', { ctrl: true, shift: true }), false)).toBe(title);
    expect(matchSearchShortcut(key('k', { meta: true }), true)).toBe(all);
    expect(matchSearchShortcut(key('K', { meta: true, shift: true }), true)).toBe(title);
    // The other platform's command key, Alt, or both command keys: no match.
    expect(matchSearchShortcut(key('k', { meta: true }), false)).toBeNull();
    expect(matchSearchShortcut(key('k', { ctrl: true }), true)).toBeNull();
    expect(matchSearchShortcut(key('k', { ctrl: true, alt: true }), false)).toBeNull();
    expect(matchSearchShortcut(key('k', { ctrl: true, meta: true }), false)).toBeNull();
    // Other letters and the bare key.
    expect(matchSearchShortcut(key('n', { ctrl: true }), false)).toBeNull();
    expect(matchSearchShortcut(key('k'), false)).toBeNull();
  });

  it('do not take an existing global shortcut (Ctrl+N, Ctrl+M, Ctrl+F, Ctrl+G, Ctrl+Shift+O, /)', () => {
    for (const [k, shift] of [
      ['n', false],
      ['m', false],
      ['f', false],
      ['g', false],
      ['o', true],
    ] as const) {
      expect(matchSearchShortcut(key(k, { ctrl: true, shift }), false)).toBeNull();
      expect(matchSearchShortcut(key(k, { meta: true, shift }), true)).toBeNull();
    }
    expect(matchSearchShortcut(key('/'), false)).toBeNull();
  });

  it('print per platform and for aria-keyshortcuts', () => {
    const [all, title] = SEARCH_BOX_SHORTCUTS as [
      (typeof SEARCH_BOX_SHORTCUTS)[number],
      (typeof SEARCH_BOX_SHORTCUTS)[number],
    ];
    expect(searchShortcutKeys(all, true)).toBe('⌘K');
    expect(searchShortcutKeys(title, false)).toBe('Ctrl+Shift+K');
    expect(searchShortcutAria(all, false)).toBe('Control+K');
    expect(searchShortcutAria(title, true)).toBe('Meta+Shift+K');
  });
});
