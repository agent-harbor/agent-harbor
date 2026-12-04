/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One live subtree that moves between two places without remounting: the
 * task page's Instructions Card, docked at the bottom or standing in the feed
 * at a pending fork's point (TDP-AREQ7, CARD-36, FST-B-57).
 *
 * The children are built once, in a wrapper element, and the wrapper is
 * moved with `appendChild` into `to` (or back home, where the component is
 * rendered). Nothing is recreated, so the card's state (the draft, its
 * attachments, an open completion) is the same instance wherever it is. A
 * DOM move blurs the focused element; the element and its caret are
 * remembered and restored (`preventScroll`), so focus stays in the card
 * through every move. Arriving in `to`, the card's field takes focus, as it
 * does when the focused control went with the move (the dismiss's ×).
 */

import { createEffect, onCleanup, type JSX } from 'solid-js';
import { isServer } from 'solid-js/web';

interface FocusMemory {
  element: HTMLElement;
  start: number | null;
  end: number | null;
  direction: 'forward' | 'backward' | 'none' | null;
}

function remember(element: HTMLElement): FocusMemory {
  const field =
    element instanceof HTMLTextAreaElement || element instanceof HTMLInputElement
      ? element
      : undefined;
  let start: number | null = null;
  let end: number | null = null;
  let direction: FocusMemory['direction'] = null;
  try {
    start = field?.selectionStart ?? null;
    end = field?.selectionEnd ?? null;
    direction = field?.selectionDirection ?? null;
  } catch {
    // An input type without a selection.
  }
  return { element, start, end, direction };
}

function restore(memory: FocusMemory): void {
  memory.element.focus({ preventScroll: true });
  const field = memory.element;
  if (
    (field instanceof HTMLTextAreaElement || field instanceof HTMLInputElement) &&
    memory.start !== null &&
    memory.end !== null
  ) {
    try {
      field.setSelectionRange(memory.start, memory.end, memory.direction ?? undefined);
    } catch {
      // An input type without a selection.
    }
  }
}

export interface RelocatableProps {
  /** Where the children stand; null or undefined: home (where this renders). */
  to: HTMLElement | null | undefined;
  /**
   * The children's main field: it takes focus arriving in `to`, and after a
   * move that removed the focused control (a dismiss button that went).
   */
  focusTarget?: (root: HTMLElement) => HTMLElement | null | undefined;
  children: JSX.Element;
  /** The moved element's own class (a terminal that fills its host: `h-full`). */
  nodeClass?: string;
  /** The home element's class and test id. */
  class?: string;
  testId?: string;
}

export function Relocatable(props: RelocatableProps): JSX.Element {
  // The subtree first, then home, on the server and on the client alike, so
  // hydration claims the same elements by the same keys: the server renders
  // home with the subtree in it, and the client finds it already there.
  const node = (
    <div class={props.nodeClass} data-relocatable="">
      {props.children}
    </div>
  ) as HTMLDivElement;
  if (isServer)
    return (
      <div class={props.class} data-testid={props.testId}>
        {node}
      </div>
    );
  const home = (<div class={props.class} data-testid={props.testId} />) as HTMLDivElement;

  // What had focus in the subtree, kept across a move's blur.
  let focused: FocusMemory | null = null;
  const onFocusIn = (event: FocusEvent) => {
    if (event.target instanceof HTMLElement) focused = remember(event.target);
  };
  const onFocusOut = (event: FocusEvent) => {
    const related = event.relatedTarget;
    if (related instanceof Node && node.contains(related)) return;
    const target = event.target;
    if (!(target instanceof HTMLElement)) return;
    // The caret as it was when focus left (a move detaches the field).
    focused = remember(target);
    queueMicrotask(() => {
      // Still in the page and nothing of ours focused: the reader left the
      // card (not a move, which restores focus before this runs).
      if (
        target.isConnected &&
        !node.contains(document.activeElement) &&
        focused?.element === target
      )
        focused = null;
    });
  };
  node.addEventListener('focusin', onFocusIn);
  node.addEventListener('focusout', onFocusOut);
  onCleanup(() => {
    node.removeEventListener('focusin', onFocusIn);
    node.removeEventListener('focusout', onFocusOut);
  });

  createEffect(() => {
    const away = props.to ?? undefined;
    const target = away ?? home;
    if (node.parentNode === target) return;
    const active = document.activeElement;
    // The field's caret as it is now (a text control keeps its selection
    // while detached); the element is the one focused before the move.
    const memory =
      active instanceof HTMLElement && node.contains(active)
        ? remember(active)
        : focused && remember(focused.element);
    target.appendChild(node);
    const field = props.focusTarget?.(node) ?? undefined;
    if (memory && node.contains(memory.element) && (!away || memory.element === field))
      restore(memory);
    else if (away || memory) field?.focus({ preventScroll: true });
  });

  return home;
}
