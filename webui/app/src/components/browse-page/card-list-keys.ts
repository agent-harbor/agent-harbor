/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The keys of a browse page's card list ({@link ../CardList}), one definition
 * for every page that lists cards: `j` / ArrowRight the next card, `k` /
 * ArrowLeft the previous one, ArrowDown / ArrowUp a grid row (`columns` cards),
 * Enter opens the focused card (or moves into its form), Escape clears the
 * focus, `/` focuses the filter box, `p` / Space peeks (where a page has it). A page adds its own keys around it (the workspace index's `[`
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

/**
 * What a key press did: the View focuses the filter box for `focus-filter`,
 * and the focused card's first control for `focus-card`.
 */
export type KeyOutcome = 'handled' | 'focus-filter' | 'focus-card' | null;

/**
 * Whether a key pressed on `target` is typed into something: a field, an
 * editable element, a textbox, or a terminal (xterm's input is a textarea, and
 * an element inside `.xterm` is the terminal's). Such keys are never the list's.
 */
export function isTypingTarget(target: EventTarget | null): boolean {
  if (typeof HTMLElement === 'undefined' || !(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  if (['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName)) return true;
  if (target.getAttribute('role') === 'textbox') return true;
  return target.closest('.xterm') !== null;
}

export interface CardListKeyActions {
  /** Move the focus `delta` cards (negative: back). */
  move: (delta: number) => void;
  /**
   * Open the focused card; `false` when no card is focused. `'focus-card'`:
   * the page moves the keyboard into the card's form instead (the inbox).
   */
  open: () => boolean | 'focus-card';
  /** Clear the focus; `false` when no card was focused. */
  clear: () => boolean;
  /** Whether the page has a filter box `/` focuses. */
  filter?: boolean;
  /** `p` / Space: toggle the focused card's peek (the inbox); absent: not the list's keys. */
  peek?: () => boolean;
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
    case 'Enter': {
      const opened = actions.open();
      return opened === 'focus-card' ? 'focus-card' : opened ? 'handled' : null;
    }
    case 'p':
    case ' ':
      if (!actions.peek) return undefined;
      return actions.peek() ? 'handled' : null;
    case 'Escape':
      return actions.clear() ? 'handled' : null;
    default:
      return undefined;
  }
}
