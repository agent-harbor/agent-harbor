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

import { For, Show, children, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import { format, t } from '../../l10n';
import { barIconButtonClass } from './bar-icon-button.js';

/** A search box's accessible name (the top bar's, the session search box's). */
export const searchLabel = () => format(t({ ctx: 'search box label' })`Search`);
/** The accessible name of a search box's drop-down list of hits. */
export const searchResultsLabel = () => format(t`Search results`);
/** A search box's list while a query runs. */
export const searchingLabel = () => format(t`Searching…`);
/** A search box's list when a query found nothing. */
export const noMatchesLabel = () => format(t`No matches`);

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
  // Each slot's content is built once (a slot read by its `Show` and again by
  // its body would build its JSX twice).
  const left = children(() => props.left);
  const crumbs = children(() => props.crumbs);
  const actions = children(() => props.actions);
  const right = children(() => props.right);
  const edgeContent = children(() => props.edge);
  const testId = () => props.testId ?? 'page-top-bar';
  const edgeAt = () => props.edgePlacement ?? 'top';
  // The top edge keeps its strip's height (10 px) on every page, with or
  // without a strip, so the bar is as tall on the home and conversation pages
  // as on a task page (WHOME-AREQ7, the operator 2026-11-19).
  const edge = () => (
    <div
      // The window-controls insets are the window's physical left and right
      // edges (app.css, window-controls.ts), which a right-to-left locale does
      // not swap: ltr:ms-… and rtl:me-… are both the left edge.
      // The activity strip is a control (its marks open popups), not part of
      // the window's drag area (TOP-58). The Windows/Linux controls span the
      // bar's full height, so the strip stops short of them too (TOP-57).
      class={`relative Nonewindow-inset:ltr:ms-[var(--window-controls-inset-start)] Nonewindow-inset:rtl:me-[var(--window-controls-inset-start)] Nonewindow-inset:ltr:me-[var(--window-controls-inset-end)] Nonewindow-inset:rtl:ms-[var(--window-controls-inset-end)] ${edgeAt() === 'top' ? 'sm:min-h-2.5' : ''} ${edgeContent() ? 'window-no-drag' : ''}`}
      data-testid={`${testId()}-edge`}
      data-placement={edgeAt()}
    >
      {edgeContent()}
    </div>
  );
  return (
    // `window-titlebar`: in the desktop app the bar is the window's drag area
    // and leaves room for the OS window controls at either end (TOP-57..TOP-59,
    // src/lib/window-controls.ts in the app): the macOS lights at the start,
    // the Windows/Linux buttons at the end, wherever the overlay reports them.
    <header
      // With the strip under the row there is no top edge: under the window
      // controls the bar keeps its 10 px above the row, so the row stays where
      // it is with the strip on top (the macOS lights' axis, y = 32, TOP-57).
      class={`window-titlebar relative z-30 flex-none border-b border-bdr-subtle bg-surface-chrome ${
        edgeAt() === 'bottom' ? 'window-inset:pt-2.5' : ''
      } ${props.class ?? ''}`}
      data-testid={testId()}
      // Its controls are touch targets on a phone (the app's touch-target
      // utility, WUI-PHONE-AREQ1 / TOP-71).
      data-touch-targets=""
    >
      <Show when={edgeAt() === 'top'}>{edge()}</Show>
      {/* The window-controls insets: the physical left and right edges, as above. */}
      <div
        class="flex h-11 min-w-0 items-center gap-1 px-2 sm:gap-1.5 sm:px-3 Nonewindow-inset:ltr:ps-[max(var(--window-controls-inset-start),0.5rem)] Nonewindow-inset:rtl:pe-[max(var(--window-controls-inset-start),0.5rem)] Nonewindow-inset:ltr:pe-[max(var(--window-controls-inset-end),0.5rem)] Nonewindow-inset:rtl:ps-[max(var(--window-controls-inset-end),0.5rem)] sm:window-inset:ltr:ps-[max(var(--window-controls-inset-start),0.75rem)] sm:window-inset:rtl:pe-[max(var(--window-controls-inset-start),0.75rem)] sm:window-inset:ltr:pe-[max(var(--window-controls-inset-end),0.75rem)] sm:window-inset:rtl:ps-[max(var(--window-controls-inset-end),0.75rem)]"
        data-testid={`${testId()}-main`}
      >
        {/* The leading controls (`topbar-toggle` between them) and the crumbs
            (`topbar-leading` before them) are spaced so the menu's glyph sits
            evenly between the sidebar toggle and the workspace crumb's ▾, as
            the eye sees them (TOP-68). */}
        <div
          class="flex min-w-0 flex-1 items-center gap-topbar-leading"
          data-testid={`${testId()}-leading`}
        >
          <Show when={left()}>
            <div class="flex flex-none items-center gap-topbar-toggle">{left()}</div>
          </Show>
          <div class="flex min-w-0 flex-1 items-center gap-1" data-testid={`${testId()}-crumbs`}>
            {crumbs()}
          </div>
        </div>
        <Show when={actions()}>
          {/* 8 px between the bar's controls (a bordered button and the bordered
              search box never sit 2 px apart: the border rule, TOP-67). */}
          <div class="flex flex-none items-center gap-2" data-testid={`${testId()}-controls`}>
            {actions()}
          </div>
        </Show>
        <Show when={right()}>
          <div class="ms-0.5 flex flex-none items-center border-s border-bdr ps-1.5">{right()}</div>
        </Show>
      </div>
      <Show when={edgeContent() && edgeAt() === 'bottom'}>{edge()}</Show>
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
      class={barIconButtonClass({ on: props.pressed === true })}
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

/** One completion of the top bar's search. */
export interface SearchCompletion {
  id: string;
  title: string;
  /** A muted second line: where it is, a snippet. */
  detail?: string;
  /** What it is (spec, code, task, session), as a small tag. */
  kind?: string;
}

export interface TopBarSearchProps {
  /** The completions of a query (the page's injected search service). */
  complete: (query: string) => Promise<SearchCompletion[]>;
  /** Opens a completion. */
  onSelect: (completion: SearchCompletion) => void;
  placeholder?: string;
  /** Whether Mod+K focuses it. Off while the page is not on screen. */
  bindShortcut?: boolean;
  disabled?: boolean;
  /** The tooltip, e.g. why the search is unavailable. */
  title?: string;
  /** How long typing pauses before a query is sent, in ms (default 150). */
  debounceMs?: number;
  /** A query typed in when it mounts, its list open and the box focused (a story's). */
  initialQuery?: string;
  testId?: string;
}

/** The top bar's search failed: the service's error. */
function searchFailed(error: string): string {
  return format(
    t({ comment: 'error: the error the search service reported' })`The search failed: ${error}`,
  );
}

const isMac = () => typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform);

type SearchState =
  | { kind: 'idle' }
  | { kind: 'loading' }
  | { kind: 'results'; items: SearchCompletion[] }
  | { kind: 'error'; message: string };

/**
 * The top bar's search: a text box whose completions drop down under it as
 * the operator types (the operator, 2026-11-19: no full-screen modal). The
 * arrows move through them, Enter opens one, Escape closes the list (a second
 * Escape leaves the box); Tab and leaving the box close it too. Mod+K focuses it, except inside a text field or the
 * terminal (Ctrl+K edits the shell's line). The completions come from the
 * page's injected search service.
 */
export function TopBarSearch(props: TopBarSearchProps): JSX.Element {
  let input: HTMLInputElement | undefined;
  let root: HTMLDivElement | undefined;
  const [query, setQuery] = createSignal('');
  const [open, setOpen] = createSignal(false);
  const [state, setState] = createSignal<SearchState>({ kind: 'idle' });
  const [active, setActive] = createSignal(0);
  let timer: ReturnType<typeof setTimeout> | undefined;
  let generation = 0;
  const listId = `${props.testId ?? 'top-bar-search'}-list`;

  const items = () => {
    const current = state();
    return current.kind === 'results' ? current.items : [];
  };
  const run = (text: string) => {
    if (timer) clearTimeout(timer);
    const mine = ++generation;
    if (!text.trim()) {
      setState({ kind: 'idle' });
      return;
    }
    setState({ kind: 'loading' });
    timer = setTimeout(() => {
      props.complete(text.trim()).then(
        found => {
          if (mine !== generation) return;
          setActive(0);
          setState({ kind: 'results', items: found });
        },
        (error: unknown) => {
          if (mine !== generation) return;
          setState({
            kind: 'error',
            message: error instanceof Error ? error.message : String(error),
          });
        },
      );
    }, props.debounceMs ?? 150);
  };
  const choose = (completion: SearchCompletion | undefined) => {
    if (!completion) return;
    setOpen(false);
    props.onSelect(completion);
  };
  const onKeyDown = (event: KeyboardEvent) => {
    const count = items().length;
    switch (event.key) {
      case 'ArrowDown':
        event.preventDefault();
        setOpen(true);
        if (count > 0) setActive(i => (i + 1) % count);
        break;
      case 'ArrowUp':
        event.preventDefault();
        if (count > 0) setActive(i => (i - 1 + count) % count);
        break;
      case 'Enter':
        if (open() && count > 0) {
          event.preventDefault();
          choose(items()[active()]);
        }
        break;
      case 'Escape':
        event.preventDefault();
        event.stopPropagation();
        if (open() && query()) setOpen(false);
        else input?.blur();
        break;
      case 'Tab':
        // The list closes and the focus moves on, as Tab does.
        setOpen(false);
        break;
    }
  };

  onMount(() => {
    if (props.initialQuery) {
      setQuery(props.initialQuery);
      // Typed in means focused: the box shows its focus ring with the list.
      input?.focus({ preventScroll: true });
      setOpen(true);
      run(props.initialQuery);
    }
    const onKey = (event: KeyboardEvent) => {
      if (props.bindShortcut === false || props.disabled) return;
      if (event.key.toLowerCase() !== 'k' || event.altKey || event.shiftKey) return;
      if (!(isMac() ? event.metaKey : event.ctrlKey)) return;
      const target = event.target instanceof Element ? event.target : null;
      if (target?.closest('.xterm, input, textarea, select, [contenteditable="true"]')) return;
      event.preventDefault();
      input?.focus();
      input?.select();
      if (query()) setOpen(true);
    };
    const onPointer = (event: PointerEvent) => {
      if (open() && root && !root.contains(event.target as Node)) setOpen(false);
    };
    window.addEventListener('keydown', onKey);
    document.addEventListener('pointerdown', onPointer);
    onCleanup(() => {
      window.removeEventListener('keydown', onKey);
      document.removeEventListener('pointerdown', onPointer);
      if (timer) clearTimeout(timer);
    });
  });

  const placeholder = () => props.placeholder ?? format(t`Search specs, tasks, sessions…`);
  const shortcutKeys = () => (isMac() ? '⌘K' : 'Ctrl K');
  const searchTitle = () => {
    const keys = shortcutKeys();
    return format(
      t({
        comment: 'keys: the shortcut that focuses the search box, such as Ctrl K',
      })`Search (${keys})`,
    );
  };
  const showList = () => open() && state().kind !== 'idle';
  return (
    <div
      ref={root}
      class="relative flex-none"
      data-testid={props.testId ?? 'top-bar-search'}
      title={props.title}
    >
      {/* Below 1024 px the box is a 28 px search button that opens into a 14rem
          box while focused, so the title keeps its room (TOP-37). Focused it
          has the 2 px brand ring (border + ring). */}
      <label
        class="group flex h-7 w-7 cursor-text items-center justify-center gap-0 rounded-md border border-bdr-interactive bg-surface-input text-secondary transition-[width,border-color] focus-within:w-56 focus-within:justify-start focus-within:gap-2 focus-within:border-brand focus-within:px-2 focus-ring-within has-[:disabled]:cursor-not-allowed has-[:disabled]:text-muted lg:w-72 lg:justify-start lg:gap-2 lg:px-2 lg:focus-within:w-72"
        title={props.title ?? searchTitle()}
      >
        <svg
          class="h-3.5 w-3.5 flex-none"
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
        <input
          ref={input}
          type="search"
          class="w-0 min-w-0 flex-none text-ellipsis bg-transparent text-xs text-text-primary placeholder:text-text-muted focus:flex-1 focus:outline-none disabled:cursor-not-allowed lg:flex-1 [&::-webkit-search-cancel-button]:hidden"
          placeholder={placeholder()}
          aria-label={searchLabel()}
          role="combobox"
          aria-autocomplete="list"
          aria-expanded={showList()}
          aria-controls={listId}
          aria-activedescendant={
            showList() && items().length > 0 ? `${listId}-${active()}` : undefined
          }
          aria-keyshortcuts={isMac() ? 'Meta+K' : 'Control+K'}
          disabled={props.disabled}
          value={query()}
          onInput={event => {
            setQuery(event.currentTarget.value);
            setOpen(true);
            run(event.currentTarget.value);
          }}
          onFocus={() => {
            if (query()) setOpen(true);
          }}
          // Leaving the box closes the list (a click on a completion keeps the
          // focus: its pointerdown is prevented).
          onBlur={() => setOpen(false)}
          onKeyDown={onKeyDown}
          data-testid={`${props.testId ?? 'top-bar-search'}-input`}
        />
        <kbd class="kbd hidden lg:inline-flex" dir="ltr">
          {shortcutKeys()}
        </kbd>
      </label>
      <Show when={showList()}>
        <div
          id={listId}
          class="popup-surface popup-list absolute end-0 top-full z-50 mt-1 max-h-[60vh] w-[28rem] max-w-[calc(100vw-1rem)] overflow-y-auto"
          role="listbox"
          aria-label={searchResultsLabel()}
          data-testid={`${props.testId ?? 'top-bar-search'}-results`}
        >
          <Show when={state().kind === 'loading'}>
            <div class="popup-item-meta px-2.5 py-1.5" role="status">
              {searchingLabel()}
            </div>
          </Show>
          <Show when={state().kind === 'error' && (state() as { message: string }).message}>
            {message => (
              <div class="px-2.5 py-1.5 text-xs text-status-error-text" role="alert">
                {searchFailed(message())}
              </div>
            )}
          </Show>
          <Show when={state().kind === 'results' && items().length === 0}>
            <div class="popup-item-meta px-2.5 py-1.5">{noMatchesLabel()}</div>
          </Show>
          <For each={items()}>
            {(item, index) => (
              <div
                id={`${listId}-${index()}`}
                role="option"
                aria-selected={index() === active()}
                class="popup-item cursor-pointer items-start"
                data-highlighted={index() === active() ? '' : undefined}
                onPointerMove={() => setActive(index())}
                onPointerDown={event => event.preventDefault()}
                onClick={() => choose(item)}
                data-testid="top-bar-search-result"
              >
                <div class="min-w-0 flex-1">
                  <div class="truncate" dir="auto">
                    {item.title}
                  </div>
                  <Show when={item.detail}>
                    <div class="popup-item-meta truncate font-mono" dir="auto">
                      {item.detail}
                    </div>
                  </Show>
                </div>
                <Show when={item.kind}>
                  <span class="mt-0.5 flex-none rounded border border-bdr-subtle px-1 text-[11px] font-medium text-secondary">
                    {item.kind}
                  </span>
                </Show>
              </div>
            )}
          </For>
        </div>
      </Show>
    </div>
  );
}

export default PageTopBar;
