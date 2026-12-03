/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The keys of a browse page's card list ({@link ../CardList}), one definition
 * for every page that lists cards: `j` / ArrowRight the next card, `k` /
 * ArrowLeft the previous one, ArrowDown / ArrowUp a grid row (`columns` cards),
 * Enter opens the focused card, Escape clears the focus, `/` focuses the
 * filter box. A page adds its own keys around it (the workspace index's `[`
 * and `]` switch tabs).
 */

/** The selection after moving `delta` rows from `current` (clamped; none selects the first). */
export function moveSelection(
  keys: readonly string[],
  current: string | undefined,
  delta: number,
): string | undefined {
  if (keys.length === 0) return undefined;
  const at = current === undefined ? -1 : keys.indexOf(current);
  if (at < 0) return keys[0];
  return keys[Math.max(0, Math.min(keys.length - 1, at + delta))];
}

/** What a key press did: the View focuses the filter box for `focus-filter`. */
export type KeyOutcome = 'handled' | 'focus-filter' | null;

export interface CardListKeyActions {
  /** Move the focus `delta` cards (negative: back). */
  move: (delta: number) => void;
  /** Open the focused card; `false` when no card is focused. */
  open: () => boolean;
  /** Clear the focus; `false` when no card was focused. */
  clear: () => boolean;
  /** Whether the page has a filter box `/` focuses. */
  filter?: boolean;
}

/**
 * The list's answer to `key`, or `undefined` when the key is not one of the
 * list's (the page may handle it). `typing`: the key was typed into a field.
 */
export function cardListKey(
  key: string,
  typing: boolean,
  columns: number,
  actions: CardListKeyActions,
): KeyOutcome | undefined {
  if (typing) return null;
  switch (key) {
    case 'j':
    case 'ArrowRight':
      actions.move(1);
      return 'handled';
    case 'k':
    case 'ArrowLeft':
      actions.move(-1);
      return 'handled';
    case 'ArrowDown':
      actions.move(columns);
      return 'handled';
    case 'ArrowUp':
      actions.move(-columns);
      return 'handled';
    case '/':
      return actions.filter ? 'focus-filter' : undefined;
    case 'Enter':
      return actions.open() ? 'handled' : null;
    case 'Escape':
      return actions.clear() ? 'handled' : null;
    default:
      return undefined;
  }
}
