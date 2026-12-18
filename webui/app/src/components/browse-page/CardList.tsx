/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The long scrollable list of cards of a browse page: the workspace index's
 * issues and AREQs (WSIX-AREQ4) and the inbox page's waiting items
 * (WINBOX-AREQ1). One implementation, so the pages list, focus, scroll and
 * take keys alike:
 *
 * - **A listbox, one Tab stop.** The list takes the focus (the `focus-ring`
 *   utility shows it) and the focused card is its active descendant
 *   (`aria-activedescendant`, `aria-selected`), marked by the card's selected
 *   state. The keys are the page's ViewModel's (`card-list-keys.ts`), read on
 *   the document so j / k work with the focus anywhere but a field; Enter
 *   counts only from inside the list (elsewhere it is the focused control's).
 * - **Cards flow into columns** of at least 20 rem: one in a narrow centre,
 *   as many as fit with the sidebars hidden. The list measures how many a row
 *   holds, so ArrowUp / ArrowDown move a row.
 * - **The focused card stays in view.** A focus the list loaded with (a link's
 *   `?item=`) is centred once the cards are laid out, and kept there while
 *   the grid reflows until the reader scrolls (WSI-28); a later focus (a key,
 *   a click) scrolls only as far as needed. Scrolling is instant (no smooth
 *   scroll), so it follows `ui.motion` without a rule of its own.
 */

import { For, createEffect, createSignal, onCleanup, onMount, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';

import { isTypingTarget, type KeyOutcome } from './card-list-keys';

/** A card's DOM id within the list `prefix` (keys may hold any character). */
export const cardDomId = (prefix: string, key: string) =>
  `${prefix}-card-${key.replace(/[^A-Za-z0-9_-]/g, '_')}`;

/** A card: the one card surface (the session cards'), in both themes; the focused one marked. */
export const cardClass = (selected: boolean) =>
  `flex min-w-0 cursor-pointer flex-col gap-1 rounded-md border p-inset-card text-start transition-colors ${
    selected
      ? 'border-brand-primary bg-surface-hover'
      : `${SESSION_CARD_SURFACE} hover:bg-surface-hover`
  }`;

/** The grid's tracks: as many columns of at least 20 rem as fit. */
const GRID_CLASS = 'grid grid-cols-[repeat(auto-fill,minmax(20rem,1fr))] gap-gutter-grid';
/**
 * One column of full-width cards, at most 60 rem, centred (the inbox: a card
 * holds a form, and the related-options matrix needs ≥ 600 px; INBP-2).
 */
const COLUMN_CLASS = 'mx-auto grid w-full max-w-[60rem] grid-cols-1 gap-gutter-grid';

/** What takes the keyboard in a card, in document order (its first control). */
const CARD_CONTROLS =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"]), [contenteditable="true"]';

/** Moves the keyboard into a card: its form's first control, else the card's first. */
export function focusCardControl(card: Element | null | undefined): boolean {
  // A card's form (`data-card-body`) first: its header's link is not where
  // the person answers.
  const first =
    card?.querySelector<HTMLElement>(
      CARD_CONTROLS.split(', ')
        .map(control => `[data-card-body] ${control}`)
        .join(', '),
    ) ?? card?.querySelector<HTMLElement>(CARD_CONTROLS);
  if (!first) return false;
  first.focus();
  return true;
}

export interface CardListProps {
  /** The cards' keys, in the order shown. */
  keys: readonly string[];
  /** The focused card's key. */
  selected: string | undefined;
  /** The DOM ids' prefix ({@link cardDomId}). */
  idPrefix: string;
  /** The listbox's accessible name. */
  label: string;
  testId: string;
  /** Each card's test id. */
  cardTestId: string;
  /** Hidden (an error, or no card to list) while the page shows its own state. */
  hidden?: boolean;
  /** `grid` (default): columns of cards; `column`: one column of full-width cards. */
  layout?: 'grid' | 'column';
  /** Whether the listing is loading: a linked focus is revealed only once it has loaded. */
  loading?: boolean;
  /** A click on a card. */
  onSelect: (key: string) => void;
  /** A key press: the ViewModel's (`typing`: into a field; `columns`: cards per row). */
  onKey?: (key: string, typing: boolean, columns: number) => KeyOutcome;
  /** `/` asked for the filter box. */
  onFocusFilter?: () => void;
  /** A card's contents (the list draws its frame). */
  card: (key: string) => JSX.Element;
  /** Extra attributes on a card's frame (`data-*` for tests). */
  cardAttributes?: (key: string) => Record<string, string>;
}

export function CardList(props: CardListProps): JSX.Element {
  let grid: HTMLUListElement | undefined;
  /** How many cards a row of the grid holds (measured; 1 in a narrow column). */
  const [columns, setColumns] = createSignal(1);
  /** How a focus still to be brought into view lands; null once the reader scrolls. */
  let reveal: ScrollLogicalPosition | null = null;
  /** Whether a focus was revealed yet: the first one (a link's) is centred. */
  let revealed = false;
  const revealSelected = () => {
    const key = props.selected;
    if (!reveal || !key || !grid) return;
    grid.querySelector(`#${cardDomId(props.idPrefix, key)}`)?.scrollIntoView?.({ block: reveal });
  };

  onMount(() => {
    const measure = () => {
      if (!grid) return;
      const tracks = getComputedStyle(grid).gridTemplateColumns.split(' ').filter(Boolean).length;
      setColumns(Math.max(1, tracks));
      // Cards reflow as the columns, fonts and sidebars settle: keep a pending
      // reveal on its card until the reader scrolls (WSI-28).
      revealSelected();
    };
    measure();
    if (typeof ResizeObserver !== 'undefined' && grid) {
      const observer = new ResizeObserver(measure);
      observer.observe(grid);
      onCleanup(() => observer.disconnect());
    }
    const scroller = grid?.parentElement;
    if (scroller) {
      const settle = () => (reveal = null);
      for (const type of ['wheel', 'touchstart', 'pointerdown'] as const) {
        scroller.addEventListener(type, settle, { passive: true });
      }
      onCleanup(() => {
        for (const type of ['wheel', 'touchstart', 'pointerdown'] as const) {
          scroller.removeEventListener(type, settle);
        }
      });
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (!props.onKey) return;
      if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;
      // Enter opens the focused card only from the list itself: elsewhere
      // (a button, a menu item, a control inside a card) it is the focused
      // control's own.
      if (event.key === 'Enter' && event.target !== grid) return;
      // Space presses a focused button or checks a box; it is the list's only
      // from the list itself or from nowhere in particular.
      if (
        event.key === ' ' &&
        event.target !== grid &&
        event.target !== document.body &&
        event.target !== document.documentElement
      ) {
        return;
      }
      const typing = isTypingTarget(event.target);
      // Escape from a control inside a card returns the keyboard to the list
      // (a terminal keeps its own Escape: it leaves by its leave key).
      if (
        event.key === 'Escape' &&
        grid &&
        event.target instanceof HTMLElement &&
        event.target !== grid &&
        grid.contains(event.target) &&
        !event.target.closest('.xterm')
      ) {
        grid.focus();
        event.preventDefault();
        return;
      }
      const outcome = props.onKey(event.key, typing, columns());
      if (outcome === 'focus-filter') props.onFocusFilter?.();
      if (outcome === 'focus-card' && props.selected) {
        focusCardControl(grid?.querySelector(`#${cardDomId(props.idPrefix, props.selected)}`));
      }
      if (outcome) event.preventDefault();
    };
    document.addEventListener('keydown', onKeyDown);
    onCleanup(() => document.removeEventListener('keydown', onKeyDown));
  });

  // Keep the focused card in view as the keyboard moves it, and bring a
  // linked item into the middle of the view once the listing has loaded
  // (WSI-28): after the loading skeletons have left and the cards are laid
  // out (the next frame), and again while the grid reflows (see `measure`),
  // so the scroll lands on the whole card, not mid-list.
  createEffect(() => {
    if (!grid || props.loading || props.keys.length === 0) return;
    const key = props.selected;
    // Only a focus the list loaded with (a link's) is centred; a click or a
    // key press later keeps the card where it is if it is in view.
    if (!key) {
      revealed = true;
      return;
    }
    reveal = revealed ? 'nearest' : 'center';
    revealed = true;
    const frame = requestAnimationFrame(revealSelected);
    onCleanup(() => cancelAnimationFrame(frame));
  });

  return (
    <ul
      ref={grid}
      role="listbox"
      aria-label={props.label}
      aria-activedescendant={props.selected ? cardDomId(props.idPrefix, props.selected) : undefined}
      tabindex="0"
      class={`${props.layout === 'column' ? COLUMN_CLASS : GRID_CLASS} rounded-md focus-ring`}
      data-testid={props.testId}
      hidden={props.hidden}
    >
      <For each={props.keys}>
        {key => (
          <li
            id={cardDomId(props.idPrefix, key)}
            role="option"
            aria-selected={props.selected === key}
            class={cardClass(props.selected === key)}
            onClick={() => props.onSelect(key)}
            data-testid={props.cardTestId}
            {...(props.cardAttributes?.(key) ?? {})}
          >
            {props.card(key)}
          </li>
        )}
      </For>
    </ul>
  );
}

/** Card-shaped skeletons in the list's columns while it loads (WSI-42). */
export function CardListSkeleton(props: {
  testId: string;
  layout?: 'grid' | 'column';
}): JSX.Element {
  return (
    <div
      class={props.layout === 'column' ? COLUMN_CLASS : GRID_CLASS}
      aria-busy="true"
      aria-label={format(t`Loading`)}
      data-testid={props.testId}
    >
      <For each={[0, 1, 2, 3, 4, 5]}>
        {i => (
          <div
            class={`flex flex-col gap-2 rounded-md border p-inset-card motion-safe:animate-pulse ${SESSION_CARD_SURFACE}`}
          >
            <div class="flex items-center justify-between">
              <span class="h-[1.125rem] w-14 rounded bg-surface-skeleton" />
              <span class="h-3 w-16 rounded bg-surface-skeleton" />
            </div>
            <span class="h-3.5 w-11/12 rounded bg-surface-skeleton" />
            <span class={`h-3.5 rounded bg-surface-skeleton ${i % 2 ? 'w-1/2' : 'w-2/3'}`} />
            <span class="h-3 w-3/4 rounded bg-surface-skeleton" />
          </div>
        )}
      </For>
    </div>
  );
}
