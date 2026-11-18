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
 * popup opened from here opens upward.
 */

import { Show, type JSX } from 'solid-js';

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
  testId?: string;
  class?: string;
}

/** The look of a plain chip of the bar, for items that have none of their own. */
export const STATUS_BAR_CHIP_CLASS =
  'inline-flex h-5 flex-none items-center gap-1 whitespace-nowrap rounded px-1.5 text-[11px] leading-none text-secondary';

export function PageStatusBar(props: PageStatusBarProps): JSX.Element {
  return (
    <div
      class={`flex h-8 min-w-0 flex-none items-center gap-3 overflow-x-auto overflow-y-hidden border-t border-bdr bg-surface-card px-2 text-[11px] [scrollbar-width:none] sm:px-3 ${props.class ?? ''}`}
      role="group"
      aria-label={props.label ?? 'Status'}
      data-testid={props.testId ?? 'page-status-bar'}
    >
      <div class="flex flex-none items-center gap-1.5" data-testid="page-status-bar-start">
        {props.start}
      </div>
      <Show when={props.end || props.trailing}>
        <div class="ml-auto flex flex-none items-center gap-1.5" data-testid="page-status-bar-end">
          {props.end}
          <Show when={props.trailing}>
            <div class="flex flex-none items-center" data-testid="page-status-bar-trailing">
              {props.trailing}
            </div>
          </Show>
        </div>
      </Show>
    </div>
  );
}

/** A thin vertical rule between groups of the status bar. */
export function StatusBarDivider(): JSX.Element {
  return <span class="h-3.5 w-px flex-none bg-bdr" aria-hidden="true" />;
}

export default PageStatusBar;
