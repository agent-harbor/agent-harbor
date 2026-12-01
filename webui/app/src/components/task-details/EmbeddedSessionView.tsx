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

import { For, Show, createEffect, createSignal, on, onCleanup, onMount, type JSX } from 'solid-js';
import { animateHeightChanges } from '@agent-harbor/webui-shared/lib/motion';

import {
  embeddedViewHeight,
  embeddedViewStartsCollapsed,
  type EmbeddedViewSize,
  type SessionViewKind,
} from '../../viewmodel/reframed-question-vm';
import { SessionViewer } from './SessionViewer';
import { TERMINAL_LEAVE_EVENT } from './TerminalPanel';

/** What can take the keyboard focus, in document order. */
const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), iframe, [tabindex]:not([tabindex="-1"]), [contenteditable="true"]';

const VIEW_TABS: readonly { kind: SessionViewKind; label: string; title: string }[] = [
  { kind: 'activity', label: 'GUI', title: "GUI: the conversation and the agent's activity" },
  { kind: 'terminal', label: 'TUI', title: "TUI: the agent's own terminal interface" },
  { kind: 'raw-llm', label: 'LLM', title: "LLM: the session's LLM traffic" },
];

export interface EmbeddedSessionViewProps {
  /** The asking session's name ("Show <session>"). */
  sessionLabel: string;
  /** The view shown: the operator's last used one (the GUI feed at first). */
  view: SessionViewKind;
  onView: (view: SessionViewKind) => void;
  /** The GUI feed, scrolled to the asking question. */
  activity: JSX.Element;
  /** The terminal (the page's one xterm moves in here) or the session's history in it. */
  terminal: JSX.Element;
  /** The LLM view. */
  llm: JSX.Element;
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
  const startCollapsed =
    typeof window !== 'undefined' && embeddedViewStartsCollapsed(window.innerWidth);
  const [shown, setShown] = createSignal(!startCollapsed);
  const [size, setSize] = createSignal<EmbeddedViewSize>('fixed');
  const [entered, setEntered] = createSignal(false);
  const [formHeight, setFormHeight] = createSignal(props.fallbackFormHeight ?? 0);
  // The terminal and the LLM view mount the first time they are shown.
  const [opened, setOpened] = createSignal<ReadonlySet<SessionViewKind>>(new Set([props.view]));
  createEffect(() => {
    const view = props.view;
    if (!opened().has(view)) setOpened(previous => new Set([...previous, view]));
  });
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

  const height = () => {
    const form = formHeight();
    if (size() === 'form' && form > 0) return form;
    return embeddedViewHeight(form);
  };

  // The box's height changes (fixed ⇄ the form's height) at the motion tokens.
  createEffect(
    on(shown, value => {
      if (!value || !box || !content) return;
      onCleanup(animateHeightChanges(box, content));
    }),
  );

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
    const onRegion = event.target === region;
    if (event.key === 'Escape') {
      const inside = !onRegion && !!region?.contains(event.target as Node);
      if (inside && entered() && props.view === 'terminal') return;
      if (inside && entered()) {
        event.preventDefault();
        leave();
      } else if (size() === 'fullscreen') {
        event.preventDefault();
        setSize('fixed');
        region?.focus({ preventScroll: true });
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
            Show {props.sessionLabel}
          </button>
        }
      >
        <div
          ref={box}
          class="flex flex-col overflow-hidden rounded border border-bdr-subtle bg-surface-page"
          classList={{
            'fixed inset-0 z-50 m-0 rounded-none border-0': size() === 'fullscreen',
          }}
          style={size() === 'fullscreen' ? undefined : { height: `${height()}px` }}
          data-testid="embedded-session-view-box"
        >
          <div ref={content} class="flex min-h-0 flex-1 flex-col">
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
                      class="ml-1 font-normal text-secondary"
                      data-testid="embedded-history-from"
                    >
                      · history from {new Date(from()).toLocaleString()}
                    </span>
                  )}
                </Show>
              </span>
              <div class="segmented flex-none">
                <div
                  class="flex items-stretch gap-0.5"
                  role="tablist"
                  aria-label={`${props.sessionLabel}: view`}
                  data-testid="embedded-session-view-tabs"
                >
                  <For each={VIEW_TABS}>
                    {tab => (
                      <button
                        type="button"
                        role="tab"
                        class="px-2 py-0.5"
                        aria-selected={props.view === tab.kind}
                        data-selected={props.view === tab.kind}
                        title={tab.title}
                        data-testid={`embedded-session-view-tab-${tab.kind}`}
                        onClick={() => props.onView(tab.kind)}
                      >
                        {tab.label}
                      </button>
                    )}
                  </For>
                </div>
              </div>
              <button
                type="button"
                class="btn btn-ghost btn-sm"
                aria-pressed={size() === 'form'}
                data-testid="embedded-session-view-fit-form"
                title={size() === 'form' ? 'Back to its own height' : "The form's full height"}
                onClick={() => setSize(size() === 'form' ? 'fixed' : 'form')}
              >
                {size() === 'form' ? 'Smaller' : 'Taller'}
              </button>
              <button
                type="button"
                class="btn btn-ghost btn-sm"
                aria-pressed={size() === 'fullscreen'}
                data-testid="embedded-session-view-fullscreen"
                title={size() === 'fullscreen' ? 'Leave full screen (Esc)' : 'Full screen'}
                onClick={() => setSize(size() === 'fullscreen' ? 'fixed' : 'fullscreen')}
              >
                {size() === 'fullscreen' ? 'Exit full screen' : 'Full screen'}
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
                Hide
              </button>
            </div>
            {/* The view: one Tab stop (Enter in, Esc out). */}
            <div
              ref={element => {
                region = element;
                // The terminal's leave key (none bound yet) leaves the view.
                element.addEventListener(TERMINAL_LEAVE_EVENT, () => leave());
              }}
              class="flex min-h-0 flex-1 flex-col overflow-auto focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-brand"
              tabindex="0"
              role="region"
              aria-label={
                props.view === 'terminal'
                  ? `${props.sessionLabel}'s terminal. Press Enter to type in it; click outside it to leave it.`
                  : `${props.sessionLabel}. Press Enter to go into it, Escape to leave it.`
              }
              data-entered={entered() ? '' : undefined}
              data-testid="embedded-session-view-region"
              onFocusIn={onFocusIn}
              onFocusOut={onFocusOut}
              onPointerDown={event => {
                if (event.target !== region) setEntered(true);
              }}
            >
              <SessionViewer
                size="embedded"
                view={props.view}
                activity={props.activity}
                terminalOpened={opened().has('terminal')}
                terminal={props.terminal}
                llmOpened={opened().has('raw-llm')}
                llm={props.llm}
              />
            </div>
          </div>
        </div>
      </Show>
    </div>
  );
}
