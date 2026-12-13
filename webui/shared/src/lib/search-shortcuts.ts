// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The global shortcuts of the top bar's search box
 * (specs/Hub-Synced-Session-Search.md, HSS-AREQ9): direct key combinations,
 * no chords, each focusing the box with a scope of the session-search
 * language entered.
 *
 * | Action                                      | Key                      |
 * | ------------------------------------------- | ------------------------ |
 * | Focus the box, no scope (search everything) | Ctrl+K / ⌘K              |
 * | Focus the box with `title:` entered         | Ctrl+Shift+K / ⌘+Shift+K |
 *
 * This is the one registry of those keys: the box's key handler matches
 * against it, and the settings page's Keyboard Shortcuts table and the status
 * bar's "All shortcuts" list print it, so the keys and their listings cannot
 * drift. A shortcut's scope is a scope key of the HSS2 catalogue (a test
 * checks it), so adding one is a data change here.
 */

import { format, t } from '../l10n';
import { sessionSearchKeyDescription } from './session-search-query.js';

/** One global shortcut of the search box. */
export interface SearchBoxShortcut {
  /** Stable id (`data-shortcut`). */
  id: string;
  /** What it does, as the listings print it. */
  label: string;
  /** The letter, lower case. */
  key: string;
  /** Whether Shift is part of the combination. */
  shift: boolean;
  /** The scope key entered in the box (`title`), or `null` for none. */
  scope: string | null;
}

/** The shortcuts, in the order the listings print them; each `label` reads in the current locale. */
export const SEARCH_BOX_SHORTCUTS: readonly SearchBoxShortcut[] = [
  {
    id: 'search-everything',
    get label() {
      return format(t`Search everything`);
    },
    key: 'k',
    shift: false,
    scope: null,
  },
  {
    id: 'search-session-titles',
    // The same words as the `title:` scope's description: one message.
    get label() {
      return sessionSearchKeyDescription('title') ?? '';
    },
    key: 'k',
    shift: true,
    scope: 'title',
  },
];

/** Whether the platform's command key is ⌘ (macOS and iOS) rather than Ctrl. */
export function platformUsesMeta(): boolean {
  return typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform);
}

/** The keys as one platform writes them: `⌘K`, `⌘+Shift+K`, `Ctrl+K`, `Ctrl+Shift+K`. */
export function searchShortcutKeys(shortcut: SearchBoxShortcut, mac: boolean): string {
  const letter = shortcut.key.toUpperCase();
  if (mac) return shortcut.shift ? `⌘+Shift+${letter}` : `⌘${letter}`;
  return shortcut.shift ? `Ctrl+Shift+${letter}` : `Ctrl+${letter}`;
}

/** The keys of both platforms, as the settings table prints them (`Ctrl+K / ⌘K`). */
export function searchShortcutKeysBothPlatforms(shortcut: SearchBoxShortcut): string {
  return `${searchShortcutKeys(shortcut, false)} / ${searchShortcutKeys(shortcut, true)}`;
}

/** The `aria-keyshortcuts` value of one platform (`Meta+Shift+K`). */
export function searchShortcutAria(shortcut: SearchBoxShortcut, mac: boolean): string {
  return [
    mac ? 'Meta' : 'Control',
    ...(shortcut.shift ? ['Shift'] : []),
    shortcut.key.toUpperCase(),
  ].join('+');
}

/** The parts of a `keydown` the matcher reads. */
export type ShortcutKeyEvent = Pick<
  KeyboardEvent,
  'key' | 'metaKey' | 'ctrlKey' | 'shiftKey' | 'altKey'
>;

/**
 * The shortcut a `keydown` presses, or `null`. The command key is ⌘ on macOS
 * and Ctrl elsewhere; the other one, and Alt, must not be held, so the
 * combinations stay exact (Ctrl+K on macOS is the terminal's kill-line).
 */
export function matchSearchShortcut(
  event: ShortcutKeyEvent,
  mac: boolean,
): SearchBoxShortcut | null {
  if (event.altKey) return null;
  if (mac ? !event.metaKey || event.ctrlKey : !event.ctrlKey || event.metaKey) return null;
  const key = event.key.toLowerCase();
  return SEARCH_BOX_SHORTCUTS.find(s => s.key === key && s.shift === event.shiftKey) ?? null;
}

/** Where typing happens: a text field, an editable element, or the terminal. */
const TYPING_TARGET =
  '.xterm, input, textarea, select, [contenteditable="true"], [contenteditable=""]';

/**
 * Whether a key pressed with focus on `target` is typing in another field
 * than `own` (the search box's input), where the search shortcuts must not
 * fire (HSS-AREQ9): Ctrl+K edits a shell's line in the terminal and a field's
 * own keys belong to it.
 */
export function typingInAnotherField(
  target: EventTarget | null,
  own: Element | undefined,
): boolean {
  if (typeof Element === 'undefined' || !(target instanceof Element)) return false;
  if (own && (target === own || own.contains(target))) return false;
  return target.closest(TYPING_TARGET) !== null;
}

/**
 * The box's text after a shortcut: its scope key and `:` alone (the caret
 * after it), or `null` for a shortcut with no scope, which keeps the text and
 * selects it, so what is typed next replaces it.
 */
export function shortcutQuery(shortcut: SearchBoxShortcut): string | null {
  return shortcut.scope === null ? null : `${shortcut.scope}:`;
}
