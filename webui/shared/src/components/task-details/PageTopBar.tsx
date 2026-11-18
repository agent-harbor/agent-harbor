/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The page top bar shared by the task details page and the home / Manager
 * conversation pages (specs/WebUI-Task-Details-Page.md, TDP-AREQ2): ONE row of
 * controls, every control the same height, and an optional thin strip (the
 * session's activity strip) as an edge of the bar: by default its top edge,
 * flush with the top of the viewport (the operator, 2026-11-18: "Let's try the
 * timeline flushed to the top edge of the viewport"); `edgePlacement="bottom"`
 * puts it back under the row.
 *
 *   [edge — full width, a few pixels tall                       ]  (top)
 *   [left] [crumbs ............................] [actions] [right]
 *   [edge                                                       ]  (bottom)
 *
 * Slots, all optional:
 *  - `left`    the leading controls: the left sidebar toggle and the menu.
 *  - `crumbs`  the breadcrumb (and what belongs to it: the priority light, the
 *              copy-branch and the progress buttons). It takes the free width
 *              and truncates; nothing paints over it.
 *  - `actions` the trailing icon actions: inbox, search, share, open in IDE.
 *  - `right`   the far-right control: the right sidebar toggle.
 *  - `edge`    a thin full-width strip drawn as the bar's top (or bottom) edge.
 *
 * Use `TopBarIconButton` and `TopBarSearch` for the actions so they share the
 * bar's one control height (28 px). Pages that do not
 * focus an initiative simply leave out what is about one (priority, copy
 * branch, progress, share, IDE).
 *
 * A pure view: no service, no state but the search box's shortcut binding.
 */

import { Show, onCleanup, onMount, type JSX } from 'solid-js';

/** The bar's icon button look: 28 px square, like every control of the bar. */
const TOP_BAR_ICON_BUTTON_CLASS =
  'inline-flex h-7 w-7 flex-none items-center justify-center rounded-md text-secondary transition-colors duration-150 hover:bg-surface-hover hover:text-heading focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60 disabled:cursor-not-allowed disabled:text-muted disabled:hover:bg-transparent';

export interface PageTopBarProps {
  left?: JSX.Element;
  crumbs?: JSX.Element;
  actions?: JSX.Element;
  right?: JSX.Element;
  /** A thin strip drawn as an edge of the bar (the activity strip). */
  edge?: JSX.Element;
  /**
   * Which edge the strip is: `top` (the default), flush with the top of the
   * page above the row, or `bottom`, under the row. A strip at the top opens
   * its popups downward (ActivityStrip's `placement="below"`).
   */
  edgePlacement?: 'top' | 'bottom';
  /**
   * The root's test id; the row is `<testId>-main` and the actions are
   * `<testId>-controls`. Defaults to `page-top-bar`.
   */
  testId?: string;
  class?: string;
}

export function PageTopBar(props: PageTopBarProps): JSX.Element {
  const testId = () => props.testId ?? 'page-top-bar';
  const edgeAt = () => props.edgePlacement ?? 'top';
  const edge = () => (
    <div class="relative" data-testid={`${testId()}-edge`} data-placement={edgeAt()}>
      {props.edge}
    </div>
  );
  return (
    <header
      class={`relative z-30 flex-none border-b border-bdr bg-surface-card ${props.class ?? ''}`}
      data-testid={testId()}
    >
      <Show when={props.edge && edgeAt() === 'top'}>{edge()}</Show>
      <div
        class="flex h-11 min-w-0 items-center gap-1 px-2 sm:gap-1.5 sm:px-3"
        data-testid={`${testId()}-main`}
      >
        <Show when={props.left}>
          <div class="flex flex-none items-center gap-0.5">{props.left}</div>
        </Show>
        <div class="flex min-w-0 flex-1 items-center gap-1" data-testid={`${testId()}-crumbs`}>
          {props.crumbs}
        </div>
        <Show when={props.actions}>
          <div class="flex flex-none items-center gap-0.5" data-testid={`${testId()}-controls`}>
            {props.actions}
          </div>
        </Show>
        <Show when={props.right}>
          <div class="ml-0.5 flex flex-none items-center border-l border-bdr pl-1.5">
            {props.right}
          </div>
        </Show>
      </div>
      <Show when={props.edge && edgeAt() === 'bottom'}>{edge()}</Show>
    </header>
  );
}

export interface TopBarIconButtonProps {
  /** The accessible name, also the tooltip unless `title` says otherwise. */
  label: string;
  title?: string;
  onClick?: (event: MouseEvent) => void;
  disabled?: boolean;
  /** Draws the button as on (a toggled panel). */
  pressed?: boolean;
  testId?: string;
  children: JSX.Element;
}

/** A 28 px icon button of the bar. The child is a 16 px icon. */
export function TopBarIconButton(props: TopBarIconButtonProps): JSX.Element {
  return (
    <button
      type="button"
      class={TOP_BAR_ICON_BUTTON_CLASS}
      classList={{ 'text-brand': props.pressed === true }}
      title={props.title ?? props.label}
      aria-label={props.label}
      aria-pressed={props.pressed}
      disabled={props.disabled}
      data-testid={props.testId}
      onClick={event => props.onClick?.(event)}
    >
      {props.children}
    </button>
  );
}

export interface TopBarSearchProps {
  /** Opens the search (the page's search panel). */
  onOpen: () => void;
  placeholder?: string;
  /** Whether Mod+K opens it. Off while the page is not on screen. */
  bindShortcut?: boolean;
  disabled?: boolean;
  /** The tooltip, e.g. why the search is unavailable. */
  title?: string;
  testId?: string;
}

const isMac = () => typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform);

/**
 * The search entry point: a field-like button with the placeholder and the
 * shortcut on wide screens, the magnifier alone on narrow ones. Mod+K opens it,
 * except inside a text field or the terminal (Ctrl+K edits the shell's line).
 */
export function TopBarSearch(props: TopBarSearchProps): JSX.Element {
  onMount(() => {
    const onKey = (event: KeyboardEvent) => {
      if (props.bindShortcut === false || props.disabled) return;
      if (event.key.toLowerCase() !== 'k' || event.altKey || event.shiftKey) return;
      if (!(isMac() ? event.metaKey : event.ctrlKey)) return;
      const target = event.target instanceof Element ? event.target : null;
      if (target?.closest('.xterm, input, textarea, select, [contenteditable="true"]')) return;
      event.preventDefault();
      props.onOpen();
    };
    window.addEventListener('keydown', onKey);
    onCleanup(() => window.removeEventListener('keydown', onKey));
  });
  const placeholder = () => props.placeholder ?? 'Search specs, tasks, sessions…';
  return (
    <button
      type="button"
      class="group inline-flex h-7 w-7 flex-none items-center justify-center gap-2 rounded-md text-secondary transition-colors duration-150 hover:bg-surface-hover hover:text-heading focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60 disabled:cursor-not-allowed disabled:text-muted disabled:hover:bg-transparent lg:w-72 lg:justify-start lg:border lg:border-bdr lg:bg-surface-page/60 lg:px-2 lg:hover:border-bdr-interactive"
      title={props.title ?? `${placeholder()} (${isMac() ? '⌘' : 'Ctrl+'}K)`}
      aria-label="Search"
      aria-keyshortcuts={isMac() ? 'Meta+K' : 'Control+K'}
      disabled={props.disabled}
      data-testid={props.testId ?? 'top-bar-search'}
      onClick={() => props.onOpen()}
    >
      <svg
        class="h-4 w-4 flex-none lg:h-3.5 lg:w-3.5"
        fill="none"
        stroke="currentColor"
        viewBox="0 0 24 24"
        aria-hidden="true"
      >
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          stroke-width="2"
          d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z"
        />
      </svg>
      <span class="hidden min-w-0 flex-1 truncate text-left text-xs text-muted group-hover:text-secondary lg:inline">
        {placeholder()}
      </span>
      <kbd class="hidden flex-none rounded border border-bdr bg-surface-hover px-1 font-mono text-[10px] leading-4 text-muted lg:inline">
        {isMac() ? '⌘K' : 'Ctrl K'}
      </kbd>
    </button>
  );
}

export default PageTopBar;
