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
 * frame's footer ({@link StatusBarSlotContext}), so the page has ONE bottom
 * row: at the left edge the inbox (`trailing`: the bell and Next in inbox),
 * then the footer's global shortcuts and the session's chips; right aligned
 * the page's other chips and the hints of the focused element (the operator,
 * 2026-11-19: "important global shortcuts go to the left, changing contextual
 * shortcuts go to the right").
 */

import {
  Show,
  children,
  createContext,
  onCleanup,
  onMount,
  useContext,
  type Accessor,
  type JSX,
} from 'solid-js';
import { Portal } from 'solid-js/web';

import { format, t } from '../../l10n';

/**
 * Where a page's status bar goes when the app frame has a bottom bar of its
 * own (the operator, 2026-11-19: "the status bar should be a single row"):
 * the frame's footer gives its right group to the page's chips and the inbox,
 * so the two bars are one. Absent (a page rendered on its own, tests): the
 * page draws its bar in place.
 */
export interface StatusBarSlot {
  /** The footer's right group, which takes the page's bar; null until mounted. */
  element: Accessor<HTMLElement | null>;
  /**
   * The footer's left group, after its New conversation hint, which takes the
   * page's `start` chips (so the right group holds only `end` and the inbox
   * and the middle shortcuts stay centred); null until mounted or absent.
   */
  startElement?: Accessor<HTMLElement | null>;
  /**
   * The footer's left edge, which takes the page's `trailing` (the inbox's bell
   * and Next in inbox, before the global shortcuts); null until mounted or absent.
   */
  inboxElement?: Accessor<HTMLElement | null>;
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
   * The inbox's bell and Next in inbox, on every page with the bar: on its
   * own the bar's last item at the right end, in the frame's footer its left
   * edge (the operator, 2026-11-19: "put the bell on the [left] edge of the
   * status bar"). Its popups open upward and outside the bar (which clips).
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

/** The look of a plain item of the bar, for items that have none of their own: the 12 px of its peers. */
export const STATUS_BAR_CHIP_CLASS =
  'inline-flex h-5 flex-none items-center gap-1 whitespace-nowrap rounded px-1.5 text-xs leading-none text-secondary';

export function PageStatusBar(props: PageStatusBarProps): JSX.Element {
  const slot = useContext(StatusBarSlotContext);
  // In the frame's footer the row is the footer's (its height, border and
  // padding); on its own it is a bar of its own.
  const startInLeft = () => !!slot?.startElement?.();
  const inboxAtLeft = () => !!slot?.inboxElement?.();
  const startGroup = (inFooter: boolean) => (
    <div
      class={`flex-none items-center gap-1.5 ${inFooter ? 'hidden 2xl:flex' : 'flex'}`}
      data-testid="page-status-bar-start"
    >
      {props.start}
    </div>
  );
  const bar = (inFooter: boolean) => {
    // `end` and the inbox are built once per bar (read by the group's `Show`
    // and again by their own would build their JSX twice). In the footer the
    // inbox is its left edge's, not the bar's.
    const end = children(() => props.end);
    const trailing = children(() => (inFooter && inboxAtLeft() ? undefined : props.trailing));
    return (
      <div
        class={`flex min-w-0 items-center gap-3 overflow-x-auto overflow-y-hidden text-[11px] [scrollbar-width:none] ${
          inFooter
            ? 'h-full flex-1 justify-end'
            : 'h-8 flex-none border-t border-bdr-subtle bg-surface-chrome px-2 sm:px-3'
        } ${props.class ?? ''}`}
        role="group"
        aria-label={props.label ?? format(t({ ctx: 'status bar' })`Status`)}
        data-testid={props.testId ?? 'page-status-bar'}
        data-in-footer={inFooter ? '' : undefined}
      >
        {/* As the window narrows the session's chips go first, then its health,
          and the inbox stays to the last; in the footer the keyboard shortcuts
          outlast the chips (the operator, 2026-11-19). In the footer the
          session's chips are its left group's. */}
        <Show when={!(inFooter && startInLeft())}>{startGroup(inFooter)}</Show>
        <Show when={end() || trailing()}>
          <div
            class="ms-auto flex flex-none items-center gap-1.5"
            data-testid="page-status-bar-end"
          >
            <Show when={end()}>
              <div class={`flex-none items-center gap-1.5 ${inFooter ? 'hidden xl:flex' : 'flex'}`}>
                {end()}
              </div>
            </Show>
            <Show when={trailing()}>
              <div class="flex flex-none items-center" data-testid="page-status-bar-trailing">
                {trailing()}
              </div>
            </Show>
          </div>
        </Show>
      </div>
    );
  };
  if (!slot) return bar(false);
  const InFooter = () => {
    onMount(() => onCleanup(slot.register()));
    return (
      <>
        <Show when={slot.startElement?.()}>
          {element => (
            <Portal
              mount={element()}
              ref={(el: HTMLDivElement) => (el.className = 'flex h-full min-w-0 items-center')}
            >
              <div
                class="flex h-full min-w-0 items-center overflow-hidden text-[11px]"
                data-testid={`${props.testId ?? 'page-status-bar'}-start-group`}
              >
                {startGroup(true)}
              </div>
            </Portal>
          )}
        </Show>
        <Show when={slot.inboxElement?.()}>
          {element => (
            <Portal
              mount={element()}
              ref={(el: HTMLDivElement) => (el.className = 'flex h-full flex-none items-center')}
            >
              <div
                class="flex h-full flex-none items-center text-[11px]"
                data-testid="page-status-bar-trailing"
              >
                {props.trailing}
              </div>
            </Portal>
          )}
        </Show>
        <Show when={slot.element()}>
          {element => (
            <Portal
              mount={element()}
              ref={(el: HTMLDivElement) =>
                (el.className = 'flex h-full min-w-0 flex-1 items-center justify-end')
              }
            >
              {bar(true)}
            </Portal>
          )}
        </Show>
      </>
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
