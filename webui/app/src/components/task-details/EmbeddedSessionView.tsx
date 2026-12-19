/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The asking session inside a Manager's reframed question
 * (specs/WebUI-Task-Details-Page.md TDP-AREQ26, "The asking session inside
 * the form"): the page's own session viewer (`SessionViewer`,
 * `size="embedded"`) with its GUI / TUI / LLM switch, in a box of its own
 * height inside the form.
 *
 * - Its height is fixed: the larger of 320 px and 40% of the form's height;
 *   it scrolls inside, and the wheel passes on to the form at its end (the
 *   browser's scroll chaining: no `overscroll-behavior` stops it).
 * - It is one Tab stop: Enter goes into it, Esc leaves it back to the form.
 * - Below 600 px it starts collapsed to a "Show <session>" row.
 * - It can be enlarged to the form's full height or to full screen; Esc
 *   returns from full screen. A height change animates through the shared
 *   size-change helper (`animateHeightChanges`, `ui.motion`); full screen is
 *   the same element drawn fixed over the page, so nothing inside remounts
 *   (the terminal keeps its xterm and its socket).
 */

import { Show, createEffect, createSignal, on, onCleanup, onMount, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { animateHeightChanges } from '@agent-harbor/webui-shared/lib/motion';

import {
  embeddedViewHeight,
  embeddedViewStartsCollapsed,
  type EmbeddedViewSize,
  type SessionViewKind,
} from '../../viewmodel/reframed-question-vm';
import { TERMINAL_LEAVE_EVENT } from './TerminalPanel';

/** What can take the keyboard focus, in document order. */
const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), iframe, [tabindex]:not([tabindex="-1"]), [contenteditable="true"]';

export interface EmbeddedSessionViewProps {
  /** The asking session's name ("Show <session>"). */
  sessionLabel: string;
  /** The view shown: the operator's last used one (the GUI feed at first). */
  view: SessionViewKind;
  /** The view switch: the page's one `SessionViewSwitch`, pointed at this view. */
  viewSwitch: JSX.Element;
  /**
   * The element the page's own session viewer moves into (the centre
   * column's, with its one feed, terminal and LLM view; TDP-AREQ26): never a
   * second viewer for the same session.
   */
  slot: (element: HTMLDivElement) => void;
  /** Whether the page's viewer is in the slot now. */
  holdsViewer: boolean;
  /** What the box says while the viewer is elsewhere (shown in the column). */
  elsewhere: JSX.Element;
  /**
   * For an async request: the moment the history starts from (the request's
   * creation), shown in the bar. Absent: the session live.
   */
  historyFrom?: string | undefined;
  /** The box is shown (true) or collapsed to its row (false). */
  onShownChange?: (shown: boolean) => void;
  /** The form's height when no form element is found (tests, a story without the strip). */
  fallbackFormHeight?: number;
}

/** The first element that takes focus after `element` (and outside it), in document order. */
function focusableAfter(element: HTMLElement): HTMLElement | undefined {
  const all = [...document.querySelectorAll<HTMLElement>(FOCUSABLE)];
  return all.find(
    candidate =>
      !element.contains(candidate) &&
      element.compareDocumentPosition(candidate) & Node.DOCUMENT_POSITION_FOLLOWING &&
      !candidate.closest('[inert]'),
  );
}

export function EmbeddedSessionView(props: EmbeddedSessionViewProps): JSX.Element {
  // Read once, when the view mounts: on a narrow window it *starts*
  // collapsed (TDP-AREQ26); a later resize leaves the operator's choice alone.
  const startsCollapsedAtMount =
    typeof window !== 'undefined' && embeddedViewStartsCollapsed(window.innerWidth);
  const [shown, setShown] = createSignal(!startsCollapsedAtMount);
  const [size, setSize] = createSignal<EmbeddedViewSize>('fixed');
  const [entered, setEntered] = createSignal(false);
  const [formHeight, setFormHeight] = createSignal(props.fallbackFormHeight ?? 0);
  createEffect(on(shown, value => props.onShownChange?.(value)));
  onCleanup(() => props.onShownChange?.(false));

  let root: HTMLDivElement | undefined;
  let region: HTMLDivElement | undefined;
  let box: HTMLDivElement | undefined;
  let content: HTMLDivElement | undefined;

  // The form's height: the scrolling form box the strip gives the open row.
  onMount(() => {
    const form = root?.closest<HTMLElement>('[data-question-form]');
    if (!form) return;
    const read = () => setFormHeight(form.clientHeight);
    read();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(read);
    observer.observe(form);
    onCleanup(() => observer.disconnect());
  });

  // The window's height, for full screen.
  const [windowHeight, setWindowHeight] = createSignal(
    typeof window === 'undefined' ? 0 : window.innerHeight,
  );
  onMount(() => {
    const onResize = () => setWindowHeight(window.innerHeight);
    window.addEventListener('resize', onResize);
    onCleanup(() => window.removeEventListener('resize', onResize));
  });

  // The content's own height: the fixed one (the larger of 320 px and 40% of
  // the form), the form's, or the window's in full screen.
  const height = () => {
    const form = formHeight();
    if (size() === 'fullscreen') return windowHeight();
    if (size() === 'form' && form > 0) return form;
    return embeddedViewHeight(form);
  };

  // Every size change (fixed ⇄ the form's height ⇄ full screen) animates
  // through the shared size-change helper, at the motion tokens
  // (Design-System.md "Size changes"): the content has its natural, set
  // height, and the box follows it.
  createEffect(
    on(shown, value => {
      if (!value || !box || !content) return;
      onCleanup(animateHeightChanges(box, content));
    }),
  );

  // Full screen is a dialog that holds the focus (the popup rules): it opens
  // on its "Exit full screen" control, Tab stays inside it, Esc leaves it, and
  // the focus returns to the control that opened it.
  let fullscreenToggle: HTMLButtonElement | undefined;
  const setFullscreen = (on: boolean) => {
    setSize(on ? 'fullscreen' : 'fixed');
    queueMicrotask(() => fullscreenToggle?.focus({ preventScroll: true }));
  };
  const trapTab = (event: KeyboardEvent): boolean => {
    if (event.key !== 'Tab' || size() !== 'fullscreen' || !box) return false;
    // The view counts as one stop, as in the form.
    const stops = [...box.querySelectorAll<HTMLElement>(FOCUSABLE)].filter(
      element => (element === region || !region?.contains(element)) && !element.closest('[inert]'),
    );
    if (stops.length === 0) return false;
    const active = document.activeElement;
    const at = stops.findIndex(
      stop => stop === active || (stop === region && region.contains(active)),
    );
    const next = event.shiftKey
      ? stops[(at <= 0 ? stops.length : at) - 1]
      : stops[(at + 1) % stops.length];
    event.preventDefault();
    next?.focus();
    return true;
  };

  const leave = () => {
    setEntered(false);
    region?.focus({ preventScroll: true });
  };
  // Enter goes into the view shown: the hidden views stay mounted but are
  // `inert`, so the first control is looked up in the visible one only.
  const enter = () => {
    setEntered(true);
    const first = region?.querySelector<HTMLElement>(
      FOCUSABLE.split(', ')
        .map(selector => `[data-session-view]:not([inert]) ${selector}`)
        .join(', '),
    );
    first?.focus({ preventScroll: true });
  };

  // Esc leaves the GUI and LLM views; from the view itself (or with focus
  // outside it) it returns from full screen. Either way the form's own Esc
  // (which closes the row) does not run: the event is marked handled.
  //
  // The TUI is not left with Esc: Esc is the agent's key there (xterm.js
  // sends it to the session and stops it), so the terminal is left with a
  // click outside it, or with the terminal's own leave key once one is
  // approved (`TERMINAL_LEAVE_EVENT`, TerminalPanel's `isTerminalLeaveKey`).
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.defaultPrevented) return;
    if (trapTab(event)) return;
    const onRegion = event.target === region;
    if (event.key === 'Escape') {
      const inside = !onRegion && !!region?.contains(event.target as Node);
      if (inside && entered() && props.view === 'terminal') return;
      if (inside && entered()) {
        event.preventDefault();
        leave();
      } else if (size() === 'fullscreen') {
        event.preventDefault();
        setFullscreen(false);
      }
      return;
    }
    if (!onRegion) return;
    if (event.key === 'Enter') {
      event.preventDefault();
      enter();
    } else if (event.key === 'Tab' && !event.shiftKey && region) {
      // One Tab stop: Tab from the view goes past its contents.
      const next = focusableAfter(region);
      if (next) {
        event.preventDefault();
        next.focus();
      }
    }
  };
  // Focus arriving inside from outside without Enter (Shift+Tab from after
  // the view) stops on the view itself; a pointer inside enters it first.
  const onFocusIn = (event: FocusEvent) => {
    if (!region || event.target === region || entered()) return;
    const from = event.relatedTarget;
    if (from instanceof Node && region.contains(from)) return;
    region.focus({ preventScroll: true });
  };
  const onFocusOut = (event: FocusEvent) => {
    const to = event.relatedTarget;
    if (region && to instanceof Node && region.contains(to)) return;
    setEntered(false);
  };

  // The texts that name the session (`session` is its name, never translated).
  const showLabel = () => {
    const session = props.sessionLabel;
    return format(
      t({ comment: 'session is the name of an agent session; expands its view.' })`Show ${session}`,
    );
  };
  const fullscreenLabel = () => {
    const session = props.sessionLabel;
    return format(
      t({
        comment: 'session is the name of an agent session shown in full screen.',
      })`${session}, full screen`,
    );
  };
  const regionLabel = () => {
    const session = props.sessionLabel;
    return props.view === 'terminal'
      ? format(
          t({
            comment: 'session is the name of an agent session whose terminal this is.',
          })`${session}'s terminal. Press Enter to type in it; click outside it to leave it.`,
        )
      : format(
          t({
            comment: 'session is the name of an agent session.',
          })`${session}. Press Enter to go into it, Escape to leave it.`,
        );
  };
  const historyFromLabel = (from: string) => {
    const when = new Date(from).toLocaleString();
    return format(
      t({
        comment: 'when is a date and time: the history shown starts at it.',
      })`history from ${when}`,
    );
  };

  return (
    <div
      ref={root}
      class="mx-2 mb-2"
      data-testid="embedded-session-view"
      data-size={size()}
      data-shown={shown() ? '' : undefined}
      onKeyDown={onKeyDown}
    >
      <Show
        when={shown()}
        fallback={
          <button
            type="button"
            class="btn btn-secondary btn-sm w-full justify-start"
            aria-expanded="false"
            data-testid="embedded-session-view-show"
            onClick={() => setShown(true)}
          >
            {showLabel()}
          </button>
        }
      >
        <div
          ref={box}
          class="flex flex-col overflow-hidden rounded border border-bdr-subtle bg-surface-page"
          classList={{
            'fixed inset-x-0 top-0 z-50 m-0 rounded-none border-0': size() === 'fullscreen',
          }}
          role={size() === 'fullscreen' ? 'dialog' : undefined}
          aria-modal={size() === 'fullscreen' ? 'true' : undefined}
          aria-label={size() === 'fullscreen' ? fullscreenLabel() : undefined}
          data-testid="embedded-session-view-box"
        >
          <div
            ref={content}
            class="flex flex-none flex-col"
            style={{ height: `${height()}px` }}
            data-testid="embedded-session-view-content"
          >
            {/* The bar: whose session, the view switch and the size controls.
                Its controls belong to the form's tab order; the view below
                them is one Tab stop. */}
            <div class="flex flex-none items-center gap-1 border-b border-bdr-subtle px-2 py-1 text-xs">
              <span
                class="min-w-0 flex-1 truncate font-medium text-heading"
                title={props.sessionLabel}
              >
                {props.sessionLabel}
                <Show when={props.historyFrom}>
                  {from => (
                    <span
                      class="ms-1 font-normal text-secondary"
                      data-testid="embedded-history-from"
                    >
                      · {historyFromLabel(from())}
                    </span>
                  )}
                </Show>
              </span>
              {props.viewSwitch}
              <button
                type="button"
                class="btn btn-ghost btn-sm"
                aria-pressed={size() === 'form'}
                data-testid="embedded-session-view-fit-form"
                title={
                  size() === 'form'
                    ? format(t`Back to its own height`)
                    : format(t`The form's full height`)
                }
                onClick={() => setSize(size() === 'form' ? 'fixed' : 'form')}
              >
                {size() === 'form' ? format(t`Smaller`) : format(t`Taller`)}
              </button>
              <button
                ref={fullscreenToggle}
                type="button"
                class="btn btn-ghost btn-sm"
                aria-pressed={size() === 'fullscreen'}
                data-testid="embedded-session-view-fullscreen"
                title={
                  size() === 'fullscreen'
                    ? format(t`Leave full screen (Esc)`)
                    : format(t`Full screen`)
                }
                onClick={() => setFullscreen(size() !== 'fullscreen')}
              >
                {size() === 'fullscreen' ? format(t`Exit full screen`) : format(t`Full screen`)}
              </button>
              <button
                type="button"
                class="btn btn-ghost btn-sm"
                aria-expanded="true"
                data-testid="embedded-session-view-hide"
                onClick={() => {
                  setSize('fixed');
                  setShown(false);
                }}
              >
                {format(t`Hide`)}
              </button>
            </div>
            {/* The view: one Tab stop (Enter in, Esc out). */}
            <div
              ref={element => {
                region = element;
                // The terminal's leave key (none bound yet) leaves the view.
                element.addEventListener(TERMINAL_LEAVE_EVENT, () => leave());
              }}
              class="flex min-h-0 flex-1 flex-col overflow-auto focus-ring focus-visible:ring-inset"
              tabindex="0"
              role="region"
              aria-label={regionLabel()}
              data-entered={entered() ? '' : undefined}
              data-testid="embedded-session-view-region"
              onFocusIn={onFocusIn}
              onFocusOut={onFocusOut}
              onPointerDown={event => {
                if (event.target !== region) setEntered(true);
              }}
            >
              <Show when={!props.holdsViewer}>{props.elsewhere}</Show>
              <div
                ref={props.slot}
                class="flex min-h-0 flex-1 flex-col"
                data-testid="embedded-session-viewer-slot"
              />
            </div>
          </div>
        </div>
      </Show>
    </div>
  );
}
