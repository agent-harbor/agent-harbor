/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The page status bar: one quiet row along the bottom of a page for what is
 * informational about the thing on screen (who runs it, its health, its
 * starting point, its cost and context). The task details page moved these
 * chips here from its header, which keeps only controls (operator,
 * 2026-11-18: "the header has gone overcrowded").
 *
 *   [start ..............................] [end] [trailing]
 *
 * The row never wraps: on a narrow screen it scrolls sideways. Chips placed
 * here should be compact (one line, details in their tooltip or popup), and a
 * popup opened from here opens upward. Inside the app frame the bar is the
 * right part of the frame's footer ({@link StatusBarSlotContext}), so the
 * page has ONE bottom row: the keyboard hints, the page's chips, the inbox.
 */

import {
  Show,
  createContext,
  onCleanup,
  onMount,
  useContext,
  type Accessor,
  type JSX,
} from 'solid-js';
import { Portal } from 'solid-js/web';

/**
 * Where a page's status bar goes when the app frame has a bottom bar of its
 * own (the operator, 2026-11-19: "the status bar should be a single row"):
 * the frame's footer, whose keyboard hints lead the row, gives its right part
 * to the page's chips and the inbox, so the two bars are one. Absent (a page
 * rendered on its own, tests): the page draws its bar in place.
 */
export interface StatusBarSlot {
  /** The footer's element that takes the page's bar; null until mounted. */
  element: Accessor<HTMLElement | null>;
  /** A page's bar is there (the footer drops what the page shows itself). */
  register: () => () => void;
}

export const StatusBarSlotContext = createContext<StatusBarSlot>();

export interface PageStatusBarProps {
  /** Left-aligned items: the session's identity and state. */
  start?: JSX.Element;
  /** Right-aligned items: health, cost, context, preferences. */
  end?: JSX.Element;
  /**
   * The last item at the right end, after `end`: the inbox's ‹ Prev, bell and
   * Next › (operator, 2026-11-18: "Let's try placing the prev <inbox> next
   * buttons in the bottom status bar, right aligned"), on every page with
   * the bar. Its popups open upward and outside the bar (which clips).
   */
  trailing?: JSX.Element;
  /** The accessible name of the row. */
  label?: string;
  /**
   * Whether the page is the one on screen (a warm task page is not): only
   * that page's bar takes the frame's footer. Default true.
   */
  active?: boolean;
  testId?: string;
  class?: string;
}

/** The look of a plain chip of the bar, for items that have none of their own. */
export const STATUS_BAR_CHIP_CLASS =
  'inline-flex h-5 flex-none items-center gap-1 whitespace-nowrap rounded px-1.5 text-[11px] leading-none text-secondary';

export function PageStatusBar(props: PageStatusBarProps): JSX.Element {
  const slot = useContext(StatusBarSlotContext);
  // In the frame's footer the row is the footer's (its height, border and
  // padding); on its own it is a bar of its own.
  const bar = (inFooter: boolean) => (
    <div
      class={`flex min-w-0 items-center gap-3 overflow-x-auto overflow-y-hidden text-[11px] [scrollbar-width:none] ${
        inFooter
          ? 'h-full flex-1'
          : 'h-8 flex-none border-t border-bdr bg-surface-card px-2 sm:px-3'
      } ${props.class ?? ''}`}
      role="group"
      aria-label={props.label ?? 'Status'}
      data-testid={props.testId ?? 'page-status-bar'}
      data-in-footer={inFooter ? '' : undefined}
    >
      {/* As the window narrows the session's chips go first, then its health and
          cost, and the inbox stays to the last (the operator, 2026-11-19). */}
      <div
        class={`flex-none items-center gap-1.5 ${inFooter ? 'hidden lg:flex' : 'flex'}`}
        data-testid="page-status-bar-start"
      >
        {props.start}
      </div>
      <Show when={props.end || props.trailing}>
        <div class="ml-auto flex flex-none items-center gap-1.5" data-testid="page-status-bar-end">
          <Show when={props.end}>
            <div class={`flex-none items-center gap-1.5 ${inFooter ? 'hidden md:flex' : 'flex'}`}>
              {props.end}
            </div>
          </Show>
          <Show when={props.trailing}>
            <div class="flex flex-none items-center" data-testid="page-status-bar-trailing">
              {props.trailing}
            </div>
          </Show>
        </div>
      </Show>
    </div>
  );
  if (!slot) return bar(false);
  const InFooter = () => {
    onMount(() => onCleanup(slot.register()));
    return (
      <Show when={slot.element()}>
        {element => (
          <Portal
            mount={element()}
            ref={(el: HTMLDivElement) => (el.className = 'flex h-full min-w-0 flex-1')}
          >
            {bar(true)}
          </Portal>
        )}
      </Show>
    );
  };
  return (
    <Show when={props.active !== false}>
      <InFooter />
    </Show>
  );
}

/** A thin vertical rule between groups of the status bar. */
export function StatusBarDivider(): JSX.Element {
  return <span class="h-3.5 w-px flex-none bg-bdr" aria-hidden="true" />;
}

export default PageStatusBar;
