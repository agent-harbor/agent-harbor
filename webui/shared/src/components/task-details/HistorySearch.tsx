/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * HistorySearch — the history sidebar's search box.
 *
 * Implements "Search box" and "Advanced search panel" of
 * `specs/Encrypted-Chat-History-Database.md`, section "Filter language and
 * advanced search in the history sidebar":
 *
 * - The text is the query of the filter language (`lib/history-query.ts`).
 *   Recognized filters render as token chips and invalid terms are
 *   underlined. The chips are drawn by a mirror layer *behind* a plain text
 *   input whose own glyphs are transparent, so keyboard editing stays plain
 *   text and the box never fights the cursor. Chips are styled with rings
 *   (box shadows) and backgrounds only, never padding or borders, so the
 *   mirror's glyphs stay aligned with the input's caret.
 * - A completion popup (`lib/history-completion.ts`) offers keys and values:
 *   ↑/↓ move, Enter or Tab accept, Esc closes. Accepting only edits the
 *   text; there is no form, so nothing is ever submitted.
 * - A toggle at the end of the box opens the advanced-search panel, which
 *   edits the same text.
 *
 * The component is controlled: the owner holds the text and decides what to
 * do with it (debouncing, the URL, the REST request).
 */

import { Present } from '../common/Present';
import {
  For,
  Show,
  createEffect,
  createMemo,
  createSignal,
  createUniqueId,
  type JSX,
} from 'solid-js';

import {
  applyHistoryCompletion,
  computeFilterCompletions,
  historyCompletionLanguage,
  type FilterCompletionLanguage,
  type HistoryCompletionItem,
  type HistoryFacets,
} from '../../lib/history-completion.js';
import { type HistoryQueryParseOptions } from '../../lib/history-query.js';
import { advancedSearchLabel, HistoryAdvancedSearchPanel } from './HistoryAdvancedSearchPanel.js';
import { format, t } from '../../l10n';

export interface HistorySearchProps {
  /** The query text. */
  value: string;
  /** Called with the new query text on every edit. */
  onChange: (value: string) => void;
  /** Completion and panel values (`GET /api/v1/chat-history/facets`). */
  facets: HistoryFacets;
  /** Time zone and clock for dates; defaults to the runtime's. */
  parseOptions?: HistoryQueryParseOptions;
  placeholder?: string;
  /**
   * The filter language of the box: its keys, sigils, values and parse. The
   * default is the history's (`historyCompletionLanguage` over `facets`); the
   * changes sidebar's filter box gives its own, so both sidebars share one
   * box, one parser and one completion (operator, 2026-11-19).
   */
  language?: FilterCompletionLanguage;
  /** The advanced panel's contents in place of the history's. */
  advancedPanel?: (panelId: string) => JSX.Element;
  /** The input's accessible name; default "Search coding and chat history". */
  inputLabel?: string;
  /** The test ids of the box, its input and its advanced toggle. */
  testId?: string;
  inputTestId?: string;
  toggleTestId?: string;
  /** The advanced toggle's name and tooltip; default "Advanced search". */
  advancedLabel?: string;
  /** No advanced panel and no toggle (a box whose language is all it offers). */
  noAdvanced?: boolean;
  /** The input element, for a view that focuses it from a key (`/`). */
  inputRef?: (input: HTMLInputElement) => void;
  /**
   * `sidebar` (the default): the sidebars' 32 px box. `bar`: the top bar's
   * 28 px box (the bar's one control height, TOP-67), for its search box.
   */
  density?: 'sidebar' | 'bar';
  /** Told whenever the completion popup opens or closes (a box that drops its own list under it). */
  onPopupChange?: (open: boolean) => void;
  /** The input's `aria-keyshortcuts` (the keys that focus it). */
  ariaKeyShortcuts?: string;
}

/** A term as the mirror draws it (any language's). */
type MirrorTerm = {
  type: string;
  start: number;
  end: number;
  text: string;
  key?: string;
  negated?: boolean;
  canonical?: string;
  error?: { code: string; message: string };
};

/** A run of query text, either between terms or one term. */
type MirrorSegment = { text: string; term?: MirrorTerm };

function mirrorSegments(text: string, terms: readonly MirrorTerm[]): MirrorSegment[] {
  const segments: MirrorSegment[] = [];
  let at = 0;
  for (const term of terms) {
    if (term.start > at) segments.push({ text: text.slice(at, term.start) });
    segments.push({ text: text.slice(term.start, term.end), term });
    at = term.end;
  }
  if (at < text.length) segments.push({ text: text.slice(at) });
  return segments;
}

/**
 * A sidebar's text input (the filter boxes, the changed-files search): the
 * app's one text field (`.input`), on the input itself or on a frame around
 * it, sized by its contents.
 */
export const SIDEBAR_INPUT_FRAME = 'input h-auto rounded-lg p-0';

export function HistorySearch(props: HistorySearchProps): JSX.Element {
  let inputRef: HTMLInputElement | undefined;
  const listboxId = createUniqueId();
  const panelId = createUniqueId();
  const [cursor, setCursor] = createSignal(props.value.length);
  const [focused, setFocused] = createSignal(false);
  const [popupWanted, setPopupWanted] = createSignal(false);
  const [activeIndex, setActiveIndex] = createSignal(0);
  const [scrollLeft, setScrollLeft] = createSignal(0);
  const [panelOpen, setPanelOpen] = createSignal(false);

  const options = () => props.parseOptions ?? {};
  const language = createMemo(
    () => props.language ?? historyCompletionLanguage(props.facets, options()),
  );
  const parsed = createMemo(() => language().parse(props.value));
  const completion = createMemo(() =>
    computeFilterCompletions(props.value, Math.min(cursor(), props.value.length), language()),
  );
  // A term still being typed (`provider:` with nothing after it yet) is not
  // an error worth shouting about while values are on offer.
  const shownError = createMemo(() => {
    const { error, items } = completion();
    if (!error) return null;
    if (error.code === 'missing_value' && items.length > 0) return null;
    return error;
  });
  const popupOpen = () =>
    focused() && popupWanted() && (completion().items.length > 0 || shownError() !== null);
  const activeItem = () => completion().items[activeIndex()];
  const advancedLabel = () => props.advancedLabel ?? advancedSearchLabel();
  createEffect(() => props.onPopupChange?.(popupOpen()));
  // The text's padding: the mirror and the input must have the same, so the
  // chips stay under the caret.
  const padding = () => (props.density === 'bar' ? 'py-[3px] pe-8 ps-2.5' : 'py-1.5 pe-8 ps-2.5');

  /** Re-reads caret and scroll position from the input. */
  const syncFromInput = () => {
    if (!inputRef) return;
    setCursor(inputRef.selectionStart ?? inputRef.value.length);
    setScrollLeft(inputRef.scrollLeft);
  };

  const accept = (item: HistoryCompletionItem) => {
    const next = applyHistoryCompletion(props.value, item);
    if (inputRef) {
      inputRef.value = next.text;
      inputRef.focus();
      inputRef.setSelectionRange(next.cursor, next.cursor);
    }
    props.onChange(next.text);
    setCursor(next.cursor);
    setActiveIndex(0);
    // After a key, its values follow; after a value the term is complete.
    setPopupWanted(item.kind === 'key');
    queueMicrotask(syncFromInput);
  };

  const onKeyDown: JSX.EventHandler<HTMLInputElement, KeyboardEvent> = event => {
    const count = completion().items.length;
    switch (event.key) {
      case 'ArrowDown':
      case 'ArrowUp': {
        if (count === 0) return;
        event.preventDefault();
        if (!popupOpen()) {
          setPopupWanted(true);
          setActiveIndex(0);
          return;
        }
        const step = event.key === 'ArrowDown' ? 1 : -1;
        setActiveIndex(i => (i + step + count) % count);
        return;
      }
      case 'Enter':
      case 'Tab': {
        const item = activeItem();
        if (!popupOpen() || !item) return;
        event.preventDefault();
        accept(item);
        return;
      }
      case 'Escape':
        if (popupOpen()) {
          // Esc belongs to the popup: page-level Esc shortcuts (the task
          // page's "back to the dashboard") must not also fire.
          event.preventDefault();
          event.stopPropagation();
          setPopupWanted(false);
        }
        return;
      default:
        return;
    }
  };

  const termIsUnderlined = (term: MirrorTerm) => {
    if (term.type !== 'invalid' || !term.error) return false;
    // `key:` still being typed at the caret: not (yet) an error.
    return !(
      term.error.code === 'missing_value' &&
      focused() &&
      cursor() === term.end &&
      (term.text.endsWith(':') || term.text.endsWith(','))
    );
  };

  return (
    <div class="space-y-2" data-testid={props.testId ?? 'history-search'}>
      <div class="relative">
        {/* The one sidebar input (WUI-HF-5, RSB-7): the input fill and the >= 3:1
            interactive boundary, the brand edge on focus. */}
        {/* Left to right in every locale: the query is the filter language,
            and the mirror follows the input's scroll in its physical axis. */}
        <div
          class={`relative ${props.density === 'bar' ? 'input h-auto rounded-md p-0' : SIDEBAR_INPUT_FRAME}`}
          dir="ltr"
        >
          {/* Mirror layer: draws the chips and underlines under the input's caret. */}
          <div
            aria-hidden="true"
            class={`pointer-events-none absolute inset-0 overflow-hidden border border-transparent ${padding()} font-mono text-xs leading-5 whitespace-pre text-primary`}
            data-history-search-mirror
          >
            <span class="inline-block" style={{ transform: `translateX(${-scrollLeft()}px)` }}>
              <For each={mirrorSegments(props.value, parsed().terms)}>
                {segment => {
                  const term = segment.term;
                  if (!term || term.type === 'text') return <span>{segment.text}</span>;
                  if (term.type === 'pending') {
                    // A `?` choosing a key: no term yet.
                    return (
                      <span class="text-muted" data-history-pending>
                        {segment.text}
                      </span>
                    );
                  }
                  if (term.type === 'filter') {
                    // A shortcut chip says its canonical form (`branch:…`) in its
                    // tooltip; the box writes it out once it loses focus. A neutral
                    // fill without an edge (the `.chip-neutral` tint; a bordered chip
                    // inside the bordered box drew two strong edges), not a brand fill
                    // (which reads as a text selection). It must keep the text's width
                    // under the caret, so its fill grows by a 2 px shadow, not padding.
                    return (
                      <span
                        class="rounded-[3px] bg-[color-mix(in_oklab,var(--text-secondary)_20%,transparent)] text-primary shadow-[0_0_0_2px_color-mix(in_oklab,var(--text-secondary)_20%,transparent)]"
                        data-history-chip
                        data-key={term.key}
                        data-negated={term.negated ? 'true' : 'false'}
                        data-canonical={term.canonical}
                        title={term.canonical}
                      >
                        {segment.text}
                      </span>
                    );
                  }
                  return (
                    <span
                      class={
                        termIsUnderlined(term)
                          ? 'text-status-error underline decoration-status-error decoration-wavy underline-offset-2'
                          : ''
                      }
                      data-history-invalid={termIsUnderlined(term) ? 'true' : 'false'}
                      title={term.error?.message}
                    >
                      {segment.text}
                    </span>
                  );
                }}
              </For>
            </span>
          </div>
          <input
            ref={el => {
              inputRef = el;
              props.inputRef?.(el);
            }}
            type="text"
            role="combobox"
            aria-autocomplete="list"
            aria-expanded={popupOpen()}
            aria-controls={listboxId}
            aria-activedescendant={
              popupOpen() && activeItem() ? `${listboxId}-${activeIndex()}` : undefined
            }
            aria-label={props.inputLabel ?? format(t`Search coding and chat history`)}
            aria-keyshortcuts={props.ariaKeyShortcuts}
            autocomplete="off"
            spellcheck={false}
            value={props.value}
            placeholder={props.placeholder ?? format(t`Search or filter… Type ? for help`)}
            data-testid={props.inputTestId ?? 'sidebar-session-search-input'}
            class={`relative w-full rounded-lg border border-transparent bg-transparent ${padding()} font-mono text-xs leading-5 text-transparent caret-brand placeholder:font-manrope placeholder:text-text-muted focus:outline-none`}
            onInput={event => {
              props.onChange(event.currentTarget.value);
              setPopupWanted(true);
              setActiveIndex(0);
              syncFromInput();
            }}
            onKeyDown={onKeyDown}
            onKeyUp={syncFromInput}
            onClick={syncFromInput}
            onSelect={syncFromInput}
            onScroll={syncFromInput}
            onFocus={() => {
              setFocused(true);
              syncFromInput();
            }}
            onBlur={() => {
              setFocused(false);
              setPopupWanted(false);
              // Shortcuts are written out once the box loses focus: `#ux` is
              // `branch:ux`, `?kind:chat` is `kind:chat`, a lone `?` goes.
              const canonical = language().canonical(props.value);
              if (canonical !== props.value) props.onChange(canonical);
            }}
          />
          <Show when={!props.noAdvanced}>
            <button
              type="button"
              // Open: a brand glyph on a brand tint with a 1 px edge; the 2 px
              // brand ring is the keyboard focus only (no browser ring).
              class={`absolute top-1/2 end-0.5 flex h-6 w-6 -translate-y-1/2 items-center justify-center rounded-md border transition-colors focus:outline-none focus-ring ${
                panelOpen()
                  ? 'border-bdr-interactive bg-brand/10 text-brand'
                  : 'border-transparent text-muted hover:bg-surface-hover hover:text-primary'
              }`}
              aria-label={advancedLabel()}
              title={advancedLabel()}
              aria-expanded={panelOpen()}
              aria-controls={panelId}
              data-testid={props.toggleTestId ?? 'history-advanced-toggle'}
              onClick={() => setPanelOpen(open => !open)}
            >
              <svg class="h-3.5 w-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M4 6h16M7 12h10M10 18h4"
                />
              </svg>
            </button>
          </Show>
        </div>
        <Show when={popupOpen()}>
          <div
            class="popup-surface absolute top-full start-0 z-50 mt-1 w-full overflow-hidden"
            data-testid="history-completion-popup"
          >
            <Present when={shownError()}>
              {error => (
                <div
                  class="border-b border-bdr-subtle px-2.5 py-1.5 text-xs text-status-error"
                  data-testid="history-completion-error"
                >
                  {error().message}
                </div>
              )}
            </Present>
            <ul
              id={listboxId}
              role="listbox"
              aria-label={format(t`Completions`)}
              class="popup-list max-h-60 overflow-y-auto"
            >
              <For each={completion().items}>
                {(item, index) => (
                  <li
                    id={`${listboxId}-${index()}`}
                    role="option"
                    aria-selected={index() === activeIndex()}
                    data-testid="history-completion-option"
                    data-kind={item.kind}
                    data-value={item.label}
                    class="popup-item cursor-pointer"
                    data-highlighted={index() === activeIndex() ? '' : undefined}
                    // mousedown, not click: the input must keep focus.
                    onMouseDown={event => {
                      event.preventDefault();
                      accept(item);
                    }}
                    onMouseEnter={() => setActiveIndex(index())}
                  >
                    <span class="truncate font-mono text-xs" dir="ltr">
                      {item.label}
                    </span>
                    <Show when={item.detail}>
                      <span class="popup-item-meta truncate">{item.detail}</span>
                    </Show>
                    <Show when={item.count !== undefined && item.count > 0}>
                      <span class="popup-item-meta ms-auto flex-shrink-0 tabular-nums">
                        {item.count}
                      </span>
                    </Show>
                  </li>
                )}
              </For>
            </ul>
          </div>
        </Show>
      </div>
      <Show when={panelOpen() && !props.noAdvanced}>
        <Show
          when={props.advancedPanel}
          fallback={
            <HistoryAdvancedSearchPanel
              id={panelId}
              value={props.value}
              onChange={props.onChange}
              facets={props.facets}
              parseOptions={options()}
            />
          }
        >
          {panel => panel()(panelId)}
        </Show>
      </Show>
    </div>
  );
}

export default HistorySearch;
