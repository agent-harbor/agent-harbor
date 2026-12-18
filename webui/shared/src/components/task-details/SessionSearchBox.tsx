/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionSearchBox — the top bar's search box, in the upper right of the
 * dashboard and of task details (specs/Hub-Synced-Session-Search.md,
 * HSS-AREQ5 to HSS-AREQ9; milestone HSS4).
 *
 * - The text is a query of the session-search language (HSS2,
 *   `lib/session-search-query.ts`), edited in the sidebars' one filter box
 *   (`HistorySearch`, at the bar's 28 px height): `?` opens the menu of keys
 *   from the catalogue, scope keys first, and choosing one inserts `key:`
 *   without the `?`; after `key:` the menu completes values; `?key:` typed by
 *   hand is accepted and written out as `key:` when the box loses focus;
 *   invalid terms are underlined.
 * - The query searches every kind of item its sources serve, narrowed by its
 *   scope keys and filters (`lib/session-search-results.ts`). The box sends
 *   the valid terms in canonical form; the hits drop down under the box,
 *   grouped and labelled by kind, each with its excerpt, its source, host and
 *   agent badges and its links (the session and its recording).
 * - Ctrl+K / ⌘K focuses the box with no scope; Ctrl+Shift+K / ⌘+Shift+K
 *   focuses it with `title:` entered (HSS-AREQ9, `lib/search-shortcuts.ts`).
 *   Neither fires while the focus is in another text field or the terminal.
 * - Keys: while the completion menu is open it owns ↑/↓/Enter/Tab/Esc; else ↑/↓
 *   move through the hits, Enter opens the active one, Esc closes the hits and
 *   a second Esc leaves the box.
 *
 * The box shares the sidebars' filter-box background (`.input`, the
 * `--surface-input` token, WHOME-AREQ9). Below 1024 px it is a 28 px search
 * button that opens into a wider box while focused, so the title keeps its
 * room (TOP-37).
 */

import {
  For,
  Show,
  createMemo,
  createSignal,
  createUniqueId,
  onCleanup,
  onMount,
  type JSX,
} from 'solid-js';

import { format, t } from '../../l10n';
import {
  SEARCH_BOX_SHORTCUTS,
  matchSearchShortcut,
  platformUsesMeta,
  searchShortcutAria,
  searchShortcutKeys,
  shortcutQuery,
  typingInAnotherField,
} from '../../lib/search-shortcuts.js';
import {
  sessionSearchCompletionLanguage,
  type SessionSearchValues,
} from '../../lib/session-search-query.js';
import {
  planSearch,
  runSearch,
  searchBoxPlaceholder,
  type SearchGroup,
  type SearchHit,
  type SearchSource,
} from '../../lib/session-search-results.js';
import { emptyHistoryFacets } from '../../lib/history-completion.js';
import { HistorySearch } from './HistorySearch.js';
import { noMatchesLabel, searchLabel, searchResultsLabel, searchingLabel } from './PageTopBar.js';

export interface SessionSearchBoxProps {
  /** The kinds of item the box searches, in the order their hits are listed. */
  sources: readonly SearchSource[];
  /**
   * The values completed after `key:` (hosts, agents, repositories). A
   * function is read once, when the box is first focused.
   */
  values?: SessionSearchValues | (() => Promise<SessionSearchValues>);
  /** Opens a hit's page (the router's navigation). */
  navigate: (href: string) => void;
  /** Whether the global shortcuts focus this box. Off while the page is not on screen. */
  bindShortcuts?: boolean;
  /** How long typing pauses before a query is sent, in ms (default 200). */
  debounceMs?: number;
  /** The root's test id; the input is `<testId>-input` and the hits `<testId>-results`. */
  testId?: string;
}

type ResultsState =
  | { kind: 'idle' }
  | { kind: 'loading' }
  | { kind: 'done'; groups: SearchGroup[] };

const DEFAULT_DEBOUNCE_MS = 200;

/**
 * A hit's kind as its tag shows it. The kind is a machine value (`session`); a
 * kind this list does not know (a page's own) is shown as given.
 */
function hitKindLabel(kind: string): string {
  switch (kind) {
    case 'session':
      return format(t({ ctx: 'search result kind' })`session`);
    case 'recording':
      return format(t({ ctx: 'search result kind' })`recording`);
    case 'conversation':
      return format(t({ ctx: 'search result kind' })`conversation`);
    default:
      return kind;
  }
}

/** What a hit's badge says, as its tooltip names it; an unknown one is shown as given. */
function badgeKindLabel(kind: string): string {
  switch (kind) {
    case 'source':
      return format(t({ ctx: 'search result badge' })`source`);
    case 'host':
      return format(t({ ctx: 'search result badge' })`host`);
    case 'agent':
      return format(t({ ctx: 'search result badge' })`agent`);
    default:
      return kind;
  }
}

/** One shortcut in the box's tooltip: what it does and its keys (`Search (Ctrl+K)`). */
function shortcutTitle(action: string, keys: string): string {
  return format(
    t({
      comment: 'action: what the shortcut does; keys: its key combination, such as Ctrl+K',
    })`${action} (${keys})`,
  );
}

export function SessionSearchBox(props: SessionSearchBoxProps): JSX.Element {
  let root: HTMLDivElement | undefined;
  let input: HTMLInputElement | undefined;
  const resultsId = createUniqueId();
  const testId = () => props.testId ?? 'session-search';
  const mac = platformUsesMeta();

  const [text, setText] = createSignal('');
  const [focused, setFocused] = createSignal(false);
  const [completionOpen, setCompletionOpen] = createSignal(false);
  const [resultsWanted, setResultsWanted] = createSignal(false);
  const [state, setState] = createSignal<ResultsState>({ kind: 'idle' });
  const [active, setActive] = createSignal(0);
  const [values, setValues] = createSignal<SessionSearchValues>(
    typeof props.values === 'object' ? props.values : {},
  );

  // The values of a function are read once, on the first focus.
  let valuesRequested = typeof props.values !== 'function';
  const requestValues = () => {
    if (valuesRequested || typeof props.values !== 'function') return;
    valuesRequested = true;
    props.values().then(setValues, () => undefined);
  };

  const language = createMemo(() => sessionSearchCompletionLanguage(values()));
  const placeholder = () => searchBoxPlaceholder(props.sources);

  // One search at a time: a newer query aborts the older one, and an answer
  // that arrives after a newer query started is dropped.
  let timer: ReturnType<typeof setTimeout> | undefined;
  let controller: AbortController | undefined;
  let lastQuery: string | null = null;
  const cancel = () => {
    if (timer) clearTimeout(timer);
    timer = undefined;
    controller?.abort();
    controller = undefined;
  };
  const search = (value: string, delay: number) => {
    const planned = planSearch(value);
    if (planned.query === lastQuery) return;
    cancel();
    lastQuery = planned.query;
    if (!planned.query) {
      setState({ kind: 'idle' });
      return;
    }
    setState({ kind: 'loading' });
    const mine = new AbortController();
    controller = mine;
    timer = setTimeout(() => {
      void runSearch(planned, props.sources, mine.signal).then(groups => {
        if (mine.signal.aborted) return;
        setActive(0);
        setState({ kind: 'done', groups });
      });
    }, delay);
  };

  const done = createMemo(() => {
    const current = state();
    return current.kind === 'done' ? current.groups : null;
  });
  const hits = createMemo(() => done()?.flatMap(g => g.hits) ?? []);
  const resultsShown = () =>
    focused() && resultsWanted() && !completionOpen() && state().kind !== 'idle';

  const onChange = (value: string) => {
    setText(value);
    setResultsWanted(true);
    search(value, props.debounceMs ?? DEFAULT_DEBOUNCE_MS);
  };

  const open = (hit: SearchHit | undefined) => {
    if (!hit) return;
    setResultsWanted(false);
    if (hit.run) hit.run();
    else if (hit.href) props.navigate(hit.href);
  };

  // Keys the completion menu did not take (it prevents the default of those it does).
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.defaultPrevented || event.target !== input) return;
    const count = hits().length;
    switch (event.key) {
      case 'ArrowDown':
      case 'ArrowUp':
        if (!resultsShown() || count === 0) return;
        event.preventDefault();
        setActive(i => (i + (event.key === 'ArrowDown' ? 1 : -1) + count) % count);
        return;
      case 'Enter':
        if (!resultsShown() || count === 0) return;
        event.preventDefault();
        open(hits()[active()]);
        return;
      case 'Escape':
        event.preventDefault();
        event.stopPropagation();
        if (resultsShown()) setResultsWanted(false);
        else input?.blur();
        return;
    }
  };

  /** Puts `value` in the box with the caret at its end, without searching yet. */
  const enter = (value: string) => {
    setText(value);
    if (input) {
      input.value = value;
      input.focus();
      input.setSelectionRange(value.length, value.length);
    }
    lastQuery = null;
    cancel();
    setState({ kind: 'idle' });
  };

  onMount(() => {
    const onShortcut = (event: KeyboardEvent) => {
      if (props.bindShortcuts === false) return;
      const shortcut = matchSearchShortcut(event, mac);
      if (!shortcut || typingInAnotherField(event.target, input)) return;
      event.preventDefault();
      const scoped = shortcutQuery(shortcut);
      if (scoped !== null) {
        enter(scoped);
        return;
      }
      input?.focus();
      input?.select();
      if (text()) setResultsWanted(true);
    };
    window.addEventListener('keydown', onShortcut);
    onCleanup(() => {
      window.removeEventListener('keydown', onShortcut);
      cancel();
    });
  });

  const keysTitle = () =>
    SEARCH_BOX_SHORTCUTS.map(s => shortcutTitle(s.label, searchShortcutKeys(s, mac))).join(' · ');

  return (
    <div
      ref={root}
      class="relative flex-none"
      data-testid={testId()}
      title={keysTitle()}
      onKeyDown={onKeyDown}
      onFocusIn={() => {
        setFocused(true);
        requestValues();
      }}
      onFocusOut={event => {
        if (!root?.contains(event.relatedTarget as Node | null)) setFocused(false);
      }}
    >
      {/* 28 px wide below 1024 px, opening into a wider box while focused
          (TOP-37); 18 rem from 1024 px. */}
      <div class="group w-7 transition-[width] focus-within:w-56 lg:w-72 lg:focus-within:w-72">
        <HistorySearch
          value={text()}
          onChange={onChange}
          facets={emptyHistoryFacets()}
          language={language()}
          density="bar"
          noAdvanced
          placeholder={placeholder()}
          inputLabel={searchLabel()}
          ariaKeyShortcuts={SEARCH_BOX_SHORTCUTS.map(s => searchShortcutAria(s, mac)).join(' ')}
          testId={`${testId()}-box`}
          inputTestId={`${testId()}-input`}
          inputRef={element => {
            input = element;
          }}
          onPopupChange={setCompletionOpen}
        />
        {/* Collapsed (below 1024 px, unfocused): the box is a search button. */}
        <div
          aria-hidden="true"
          class="pointer-events-none absolute inset-0 flex w-7 items-center justify-center rounded-md border border-bdr-interactive bg-surface-input text-secondary group-focus-within:hidden lg:hidden"
        >
          <svg class="h-3.5 w-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z"
            />
          </svg>
        </div>
      </div>
      <Show when={resultsShown()}>
        <div
          id={resultsId}
          class="popup-surface popup-list absolute end-0 top-full z-50 mt-1 max-h-[60vh] w-[32rem] max-w-[calc(100vw-1rem)] overflow-y-auto"
          role="region"
          aria-label={searchResultsLabel()}
          aria-live="polite"
          data-testid={`${testId()}-results`}
          data-state={state().kind}
          // The focus stays in the box: a click on a hit opens it.
          onMouseDown={event => event.preventDefault()}
        >
          <Show when={state().kind === 'loading'}>
            <div class="popup-item-meta px-2.5 py-1.5" role="status">
              {searchingLabel()}
            </div>
          </Show>
          <Show when={done()}>
            {groups => (
              <ResultGroups
                groups={groups()}
                active={active()}
                onActive={setActive}
                onOpen={open}
                testId={testId()}
              />
            )}
          </Show>
        </div>
      </Show>
    </div>
  );
}

/** A kind's search that failed: its plural (`Sessions`) and the server's error. */
function searchFailed(source: string, error: string): string {
  return format(
    t({
      comment:
        'source: the kind of item searched, a plural such as Sessions; error: the error the server sent',
    })`${source}: the search failed: ${error}`,
  );
}

/** The hits, a group per kind, or why there are none. */
function ResultGroups(props: {
  groups: SearchGroup[];
  active: number;
  onActive: (index: number) => void;
  onOpen: (hit: SearchHit) => void;
  testId: string;
}): JSX.Element {
  const total = () => props.groups.reduce((n, g) => n + g.hits.length, 0);
  const failed = () => props.groups.filter(g => g.error !== undefined);
  // Each hit's index among all the hits, for the keyboard's active one.
  const offset = (groupIndex: number) =>
    props.groups.slice(0, groupIndex).reduce((n, g) => n + g.hits.length, 0);
  return (
    <>
      <For each={failed()}>
        {group => (
          <div
            class="px-2.5 py-1.5 text-xs text-status-error-text"
            role="alert"
            data-testid={`${props.testId}-error`}
            data-source={group.source.id}
          >
            {searchFailed(group.source.label, group.error ?? '')}
          </div>
        )}
      </For>
      <Show when={total() === 0 && failed().length < props.groups.length}>
        <div class="popup-item-meta px-2.5 py-1.5" data-testid={`${props.testId}-no-hits`}>
          {noMatchesLabel()}
        </div>
      </Show>
      <Show when={props.groups.length === 0}>
        <div class="popup-item-meta px-2.5 py-1.5" data-testid={`${props.testId}-no-hits`}>
          {format(t`No kind of item takes these filters`)}
        </div>
      </Show>
      <For each={props.groups.filter(g => g.hits.length > 0)}>
        {group => (
          <section data-source={group.source.id} data-testid={`${props.testId}-group`}>
            <h3 class="popup-section-label">{group.source.label}</h3>
            <ul>
              <For each={group.hits}>
                {(hit, index) => {
                  const at = () => offset(props.groups.indexOf(group)) + index();
                  return (
                    <SearchHitRow
                      hit={hit}
                      active={at() === props.active}
                      onPointer={() => props.onActive(at())}
                      onOpen={() => props.onOpen(hit)}
                    />
                  );
                }}
              </For>
            </ul>
          </section>
        )}
      </For>
    </>
  );
}

/** One hit: its title (the link to its page), kind, excerpt, badges and links. */
function SearchHitRow(props: {
  hit: SearchHit;
  active: boolean;
  onPointer: () => void;
  onOpen: () => void;
}): JSX.Element {
  // A plain click opens the hit through the router; a modified click (a new
  // tab or window) is the browser's.
  const onTitleClick = (event: MouseEvent) => {
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
      return;
    }
    event.preventDefault();
    props.onOpen();
  };
  return (
    <li
      class="popup-item cursor-pointer items-start"
      data-highlighted={props.active ? '' : undefined}
      aria-current={props.active ? 'true' : undefined}
      data-testid="search-hit"
      data-kind={props.hit.kind}
      data-key={props.hit.key}
      onPointerMove={() => props.onPointer()}
      onClick={event => {
        // A click on the row's background opens it too; its links handle their own.
        if (event.target instanceof Element && event.target.closest('a, button')) return;
        props.onOpen();
      }}
    >
      <div class="min-w-0 flex-1">
        <Show
          when={props.hit.href}
          fallback={
            <button
              type="button"
              class="block w-full truncate text-start text-primary"
              dir="auto"
              data-testid="search-hit-title"
              onClick={() => props.onOpen()}
            >
              {props.hit.title}
            </button>
          }
        >
          {href => (
            <a
              href={href()}
              class="block truncate text-primary hover:underline"
              dir="auto"
              data-testid="search-hit-title"
              onClick={onTitleClick}
            >
              {props.hit.title}
            </a>
          )}
        </Show>
        <Show when={props.hit.excerpt}>
          {excerpt => (
            <div class="popup-item-meta line-clamp-2" dir="auto" data-testid="search-hit-excerpt">
              {excerpt()}
            </div>
          )}
        </Show>
        <Show when={props.hit.badges.length > 0 || props.hit.links.length > 0}>
          <div class="mt-1 flex flex-wrap items-center gap-1">
            <For each={props.hit.badges}>
              {badge => (
                <span
                  class="chip chip-neutral normal-case"
                  data-badge={badge.kind}
                  title={badgeKindLabel(badge.kind)}
                >
                  {badge.label}
                </span>
              )}
            </For>
            <For each={props.hit.links}>
              {link => (
                <a
                  href={link.href}
                  class="ms-1 text-xs text-brand hover:underline"
                  data-link={link.kind}
                >
                  {link.label}
                </a>
              )}
            </For>
          </div>
        </Show>
      </div>
      <span class="mt-0.5 flex-none rounded border border-bdr-subtle px-1 text-[11px] font-medium text-secondary">
        {hitKindLabel(props.hit.kind)}
      </span>
    </li>
  );
}

export default SessionSearchBox;
