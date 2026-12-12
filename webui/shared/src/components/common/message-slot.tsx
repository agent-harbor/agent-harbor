/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Rendering elements inside a localized sentence (specs/Localization.md
 * § Message format and message IDs: sentences are never concatenated from
 * fragments). The sentence is one message whose placeholders are bound to
 * {@link MESSAGE_SLOTS} values; the caller formats it and renders the result
 * with {@link SlottedText}, which puts an element (a `<code>` name, a
 * countdown with its own test ID) where each slot is. A translation is free
 * to move or reorder the placeholders.
 */

import { createMemo, For, type JSX } from 'solid-js';

/**
 * The values bound to the placeholders that elements replace, in slot order:
 * private-use characters (U+E000, U+E001, U+E002), which no message text or
 * user value contains.
 */
export const MESSAGE_SLOTS = ['', '', ''] as const;

/** The first slot, for a sentence with one element. */
export const MESSAGE_SLOT = MESSAGE_SLOTS[0];

/**
 * The text before and after {@link MESSAGE_SLOT} in a message formatted with
 * one element, for a caller that wraps that part itself. A translation that
 * dropped the placeholder is all "before", and the element follows it.
 */
export function aroundSlot(text: string): [string, string] {
  const at = text.indexOf(MESSAGE_SLOT);
  return at < 0 ? [text, ''] : [text.slice(0, at), text.slice(at + MESSAGE_SLOT.length)];
}

/** A run of a formatted message: its text, or the index of the slot found there. */
export type SlotPiece = { text: string; slot?: undefined } | { text?: undefined; slot: number };

/**
 * Splits a formatted message at its slots, in the order the translation put
 * them. Text without a slot (a translation that dropped a placeholder) is a
 * single text piece, so it still shows.
 */
export function piecesAtSlots(text: string): SlotPiece[] {
  const pieces: SlotPiece[] = [];
  let run = '';
  for (const char of text) {
    const slot = (MESSAGE_SLOTS as readonly string[]).indexOf(char);
    if (slot < 0) {
      run += char;
      continue;
    }
    if (run !== '') pieces.push({ text: run });
    run = '';
    pieces.push({ slot });
  }
  if (run !== '') pieces.push({ text: run });
  return pieces;
}

/**
 * Renders a formatted message with an element at each slot: `slots[i]` makes
 * the element of slot `i`, and `wrapText`, when given, wraps each run of the
 * message's own text (for its styling).
 */
export function SlottedText(props: {
  text: string;
  slots: readonly (() => JSX.Element)[];
  wrapText?: (text: string) => JSX.Element;
}): JSX.Element {
  const pieces = createMemo(() => piecesAtSlots(props.text));
  return (
    <For each={pieces()}>
      {piece =>
        piece.slot === undefined
          ? (props.wrapText?.(piece.text) ?? piece.text)
          : props.slots[piece.slot]?.()
      }
    </For>
  );
}
