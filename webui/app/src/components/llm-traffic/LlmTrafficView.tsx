/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM view (specs/LLM-Traffic-Visualizer.md § "WebUI redesign: the
 * LLM view", LTV-AREQ1..9): the task page's LLM centre view and the
 * `/traffic/{id}` page, one component. It lays itself out by its container's
 * width (stacked under about 900 px, side by side above, with a splitter),
 * and composes the toolbar, the list, its totals footer and the selected
 * exchange's detail. Keyboard first (LTV-AREQ6, `traffic-keys.ts`). The view
 * keeps no data of its own: the view model owns the list, the selection, the
 * query and the details; the view keeps only layout choices (the split, the
 * columns, the time format, which it remembers per viewer).
 */

import {
  createEffect,
  createMemo,
  createSignal,
  For,
  on,
  onCleanup,
  onMount,
  Show,
  type JSX,
} from 'solid-js';

import { format, t, tn } from '@agent-harbor/webui-shared/l10n';
import type { LlmTrafficExchangeDetail, LlmTrafficList } from '@agent-harbor/rest-client';

import {
  laneCells,
  trafficEmptyState,
  tunnelPanel,
  type TrafficSearchResult,
} from '~/viewmodel/llm-traffic-vm';
import {
  cycleThread,
  DEFAULT_SORT,
  nextSort,
  parseTrafficQuery,
  relatedRows,
  rowMatches,
  sortRows,
  toggleTerm,
  totalsLine,
  trafficCompletionLanguage,
  trafficRows,
  visibleColumns,
  visibleTotals,
  type TrafficColumn,
  type TrafficRow as TrafficRowModel,
  type TrafficSort,
} from '~/viewmodel/llm-traffic-table';
import { ExchangeDetail, DETAIL_TABS, type CopyKind, type DetailTab } from './ExchangeDetail';
import { TRAFFIC_KEYS, trafficKeyAction, type TrafficKeyAction } from './traffic-keys';
import { ROW_HEIGHT, TrafficTable } from './TrafficTable';
import { TrafficFooter } from './TrafficFooter';
import { MenuItem, PopupMenu, TrafficToolbar } from './TrafficToolbar';

/** The configuration line that turns body capture on: a config key and value, never translated. */
const CAPTURE_SETTING = '[monitoring] record-llm-traffic-in-ahr = true';

/** A key's label as All shortcuts shows it (`g`, `T`), for a menu item's hint. */
const keyLabel = (action: TrafficKeyAction): string =>
  TRAFFIC_KEYS.find(entry => entry.action === action)?.label ?? '';

/** Under this container width the list and the detail stack. */
export const STACK_BELOW_PX = 900;

const STORAGE_KEY = 'ah.rawLlm.layout';

interface LayoutPrefs {
  /** The list's share of the height when stacked, 0.2–0.8. */
  split: number;
  /** The list's share of the width side by side, 0.2–0.8. */
  splitWide: number;
  hidden: TrafficColumn[];
  absoluteTime: boolean;
}

function readPrefs(): LayoutPrefs {
  const fallback: LayoutPrefs = { split: 0.42, splitWide: 0.6, hidden: [], absoluteTime: false };
  try {
    const raw = globalThis.localStorage?.getItem(STORAGE_KEY);
    return raw ? { ...fallback, ...(JSON.parse(raw) as Partial<LayoutPrefs>) } : fallback;
  } catch {
    return fallback;
  }
}

function writePrefs(prefs: LayoutPrefs): void {
  try {
    globalThis.localStorage?.setItem(STORAGE_KEY, JSON.stringify(prefs));
  } catch {
    // A private window: the layout is not remembered.
  }
}

export interface LlmTrafficViewProps {
  sessionId: string;
  /** The list; undefined while it loads (skeleton rows). */
  list: LlmTrafficList | undefined;
  loadError: string | undefined;
  onRetryLoad: () => void;
  qMatches: TrafficSearchResult | null;
  query: string;
  onQuery: (query: string) => void;
  selectedId: string | undefined;
  onSelect: (id: string) => void;
  detail: LlmTrafficExchangeDetail | undefined;
  detailLoading: boolean;
  detailError: string | undefined;
  onRetryDetail: () => void;
  /** The previous request of the selected exchange's thread (Turn, when the server sent no delta). */
  previous: LlmTrafficExchangeDetail | undefined;
  compare: LlmTrafficExchangeDetail | undefined;
  compareLoading: boolean;
  comparePicked: boolean;
  onCompare: (id: string | undefined) => void;
  live: boolean;
  follow: boolean;
  onFollow: (follow: boolean) => void;
  /** Exchanges that arrived while not following. */
  newCount: number;
  harUrl: string;
  jsonlUrl: string;
  /** Show times in UTC (tests); the viewer's zone otherwise. */
  utc?: boolean;
  /** The feed at an exchange's moment; absent on the `/traffic` page. */
  onGui?: ((atMs: number) => void) | undefined;
  /** The terminal at an exchange's moment; absent on the `/traffic` page. */
  onTui?: ((atMs: number) => void) | undefined;
  onCopy: (kind: CopyKind, detail: LlmTrafficExchangeDetail) => void;
  /** Tells the view which tab to open (a test, a deep link). */
  initialTab?: DetailTab;
}

/** The empty list under a filter: the query (filter syntax, shown as typed) and how many rows it hides. */
function noMatchText(query: string, count: number): string {
  return count > 0
    ? format(
        tn(
          'No exchange matches {$query} ({$count} hidden).',
          'No exchange matches {$query} ({$count} hidden).',
          { count, query },
        ),
      )
    : format(t({ comment: 'query is the filter the user typed' })`No exchange matches ${query}.`);
}

function capReachedText(maxBytes: number): string {
  const bytes = maxBytes.toLocaleString();
  return format(
    t({
      comment: 'bytes is a byte count',
    })`The capture stopped at its limit (${bytes} bytes); later exchanges are not recorded.`,
  );
}

function connectionsText(opened: number, refused: number): string {
  return format(
    t({
      comment: 'counts of proxy connections',
    })`Connections: ${opened} opened, ${refused} refused`,
  );
}

function loadErrorText(error: string): string {
  return format(
    t({ comment: 'error is the server error' })`Could not read the LLM traffic: ${error}`,
  );
}

function newPillText(count: number): string {
  return format(tn('{$count} new ↓', '{$count} new ↓', { count }));
}

function exchangeMenuLabel(seq: number | undefined): string {
  const number = seq ?? '';
  return format(t({ comment: 'number is the exchange sequence number' })`Exchange #${number}`);
}

/** Skeleton rows while the list loads (LTV-AREQ8). */
function Skeleton(): JSX.Element {
  return (
    <div
      data-testid="llm-traffic-skeleton"
      aria-busy="true"
      aria-label={format(t`Loading the exchanges`)}
    >
      <For each={[0, 1, 2, 3, 4, 5, 6, 7]}>
        {index => (
          <div class="flex h-6 items-center gap-2 px-2">
            <span class="h-2 w-3 rounded bg-surface-skeleton" />
            <span class="h-2 w-6 rounded bg-surface-skeleton" />
            <span class="h-2 w-12 rounded bg-surface-skeleton" />
            <span
              class="h-2 rounded bg-surface-skeleton"
              style={{ width: `${30 + ((index * 37) % 50)}%` }}
            />
          </div>
        )}
      </For>
    </div>
  );
}

export function LlmTrafficView(props: LlmTrafficViewProps): JSX.Element {
  let root: HTMLDivElement | undefined;
  let listScroller: HTMLDivElement | undefined;
  let detailPane: HTMLDivElement | undefined;
  let filterInput: HTMLInputElement | undefined;
  const utc = () => props.utc ?? false;
  const [width, setWidth] = createSignal(800);
  const [height, setHeight] = createSignal(600);
  const [prefs, setPrefs] = createSignal<LayoutPrefs>(readPrefs());
  const updatePrefs = (patch: Partial<LayoutPrefs>) => {
    const next = { ...prefs(), ...patch };
    setPrefs(next);
    writePrefs(next);
  };
  const [sort, setSort] = createSignal<TrafficSort>(DEFAULT_SORT);
  const [tab, setTab] = createSignal<DetailTab>(props.initialTab ?? 'turn');
  const [maximized, setMaximized] = createSignal(false);
  const [copyOpen, setCopyOpen] = createSignal(false);
  /** The row context menu: GUI and TUI at the exchange's moment. */
  const [rowMenu, setRowMenu] = createSignal<{ id: string; at: { x: number; y: number } }>();
  const hasMoments = () => !!props.onGui || !!props.onTui;
  const momentOf = (id: string) =>
    allRows().find(row => row.summary.id === id)?.summary.startedAtMs;

  onMount(() => {
    if (!root || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(entries => {
      const box = entries[0]?.contentRect;
      if (box && box.width > 0) {
        setWidth(box.width);
        setHeight(box.height);
      }
    });
    observer.observe(root);
    onCleanup(() => observer.disconnect());
  });
  const stacked = () => width() < STACK_BELOW_PX;
  /** The toolbar's two rows (the 42 px bar and the filter row). */
  const TOOLBAR_PX = 94;

  const list = () => props.list;
  const query = createMemo(() => parseTrafficQuery(props.query));
  const allRows = createMemo(() => trafficRows(list()?.exchanges ?? [], list()?.threads ?? []));
  const filtered = createMemo(() =>
    allRows().filter(row => rowMatches(row, query(), props.qMatches)),
  );
  const rows = createMemo(() => sortRows(filtered(), sort()));
  // Lanes follow time order: in another order the gutter is drawn per row only.
  const cells = createMemo(() =>
    laneCells(
      rows().map(row => row.summary),
      list()?.threads ?? [],
    ),
  );
  const lanes = () => cells()[0]?.length ?? 1;
  const listWidth = () => (stacked() ? width() : width() * prefs().splitWide);
  const share = () => (stacked() ? prefs().split : prefs().splitWide);
  const setShare = (value: number) =>
    updatePrefs(stacked() ? { split: value } : { splitWide: value });
  const columns = createMemo(() => visibleColumns(listWidth(), lanes(), new Set(prefs().hidden)));
  const origin = createMemo(() => {
    const starts = allRows()
      .map(row => row.summary.startedAtMs)
      .filter((ms): ms is number => ms !== undefined);
    return starts.length ? Math.min(...starts) : undefined;
  });
  const inference = createMemo(
    () => allRows().filter(row => row.summary.inference && row.thread?.kind !== 'other').length,
  );
  const totals = createMemo(() => visibleTotals(rows(), inference()));
  const related = createMemo(() => relatedRows(allRows(), props.selectedId));
  const selectedRow = createMemo(() => allRows().find(row => row.summary.id === props.selectedId));
  const language = createMemo(() => trafficCompletionLanguage(allRows(), list()?.threads ?? []));
  const position = createMemo(() => ({
    index: rows().findIndex(row => row.summary.id === props.selectedId),
    count: rows().length,
  }));

  // A deep-linked tab, or a new selection's: the view keeps the viewer's tab.
  createEffect(
    on(
      () => props.initialTab,
      next => next && setTab(next),
      { defer: true },
    ),
  );

  const step = (by: -1 | 1, filter?: (row: TrafficRowModel) => boolean) => {
    const all = rows();
    if (all.length === 0) return;
    let at = all.findIndex(row => row.summary.id === props.selectedId);
    for (let i = 0; i < all.length; i++) {
      at = at < 0 ? (by > 0 ? 0 : all.length - 1) : at + by;
      const row = all[at];
      if (!row) return;
      if (!filter || filter(row)) {
        props.onSelect(row.summary.id);
        return;
      }
    }
  };
  const stepThread = (by: -1 | 1) => {
    const target = by < 0 ? selectedRow()?.previousId : selectedRow()?.nextId;
    if (target) props.onSelect(target);
  };

  const keydown = (event: KeyboardEvent) => {
    const target = event.target as HTMLElement | null;
    const inField =
      !!target &&
      (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable);
    if (inField) {
      if (event.key === 'Escape' && target?.closest('[data-testid="llm-traffic-filter"]')) {
        // Leaves the filter for the list (the completion popup closes first).
        if (
          !target.getAttribute('aria-expanded') ||
          target.getAttribute('aria-expanded') === 'false'
        ) {
          (target as HTMLInputElement).blur();
          listScroller?.focus();
        }
      }
      return;
    }
    if (target?.closest('[role="menu"]')) return;
    // Enter and Space keep activating the button, tab or link they are pressed on.
    const control = target?.closest(
      'button, a, [role="tab"], [role="radio"], [role="switch"], summary',
    );
    if (control && (event.key === 'Enter' || event.key === ' ')) return;
    const entry = trafficKeyAction(event);
    if (!entry) return;
    const handled = (() => {
      switch (entry.action) {
        case 'next':
          step(1);
          return true;
        case 'previous':
          step(-1);
          return true;
        case 'next-in-thread':
          stepThread(1);
          return true;
        case 'previous-in-thread':
          stepThread(-1);
          return true;
        case 'next-error':
          step(1, row => row.summary.state === 'error' || row.summary.state === 'incomplete');
          return true;
        case 'previous-error':
          step(-1, row => row.summary.state === 'error' || row.summary.state === 'incomplete');
          return true;
        case 'focus-detail':
          detailPane?.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]')?.focus();
          return true;
        case 'focus-list':
          if (copyOpen()) setCopyOpen(false);
          else listScroller?.focus();
          return true;
        case 'tab': {
          const next = DETAIL_TABS[Number(event.key) - 1];
          if (next) setTab(next[0]);
          return true;
        }
        case 'filter':
          filterInput?.focus();
          return true;
        case 'toggle-errors':
          props.onQuery(toggleTerm(props.query, '!error'));
          return true;
        case 'toggle-other':
          props.onQuery(toggleTerm(props.query, 'kind:other'));
          return true;
        case 'cycle-thread':
          props.onQuery(cycleThread(props.query, list()?.threads ?? []));
          return true;
        case 'follow':
          if (props.live) props.onFollow(!props.follow);
          return props.live;
        case 'gui': {
          const at = selectedRow()?.summary.startedAtMs;
          if (props.onGui && at !== undefined) props.onGui(at);
          return !!props.onGui;
        }
        case 'tui': {
          const at = selectedRow()?.summary.startedAtMs;
          if (props.onTui && at !== undefined) props.onTui(at);
          return !!props.onTui;
        }
        case 'copy':
          if (props.detail) setCopyOpen(true);
          return true;
        case 'row-menu': {
          // The selected row's context menu, under the row.
          const id = props.selectedId;
          const element = id
            ? listScroller?.querySelector<HTMLElement>(`[data-exchange-id="${CSS.escape(id)}"]`)
            : undefined;
          if (!id || !element || !hasMoments()) return false;
          const box = element.getBoundingClientRect();
          setRowMenu({ id, at: { x: box.left + 24, y: box.bottom } });
          return true;
        }
        case 'maximize':
          setMaximized(value => !value);
          return true;
      }
    })();
    if (handled) {
      event.preventDefault();
      event.stopPropagation();
    }
  };

  // The splitter: a drag sets the list's share.
  const startDrag = (event: PointerEvent) => {
    event.preventDefault();
    const box = root?.getBoundingClientRect();
    if (!box) return;
    const move = (e: PointerEvent) => {
      const share = stacked()
        ? (e.clientY - box.top - 40) / Math.max(1, box.height - 40)
        : (e.clientX - box.left) / box.width;
      setShare(Math.min(0.8, Math.max(0.2, share)));
    };
    const up = () => {
      document.removeEventListener('pointermove', move);
      document.removeEventListener('pointerup', up);
    };
    document.addEventListener('pointermove', move);
    document.addEventListener('pointerup', up);
  };
  const splitterKeys = (event: KeyboardEvent) => {
    const delta = { ArrowUp: -0.05, ArrowLeft: -0.05, ArrowDown: 0.05, ArrowRight: 0.05 }[
      event.key
    ];
    if (delta === undefined) return;
    event.preventDefault();
    event.stopPropagation();
    setShare(Math.min(0.8, Math.max(0.2, share() + delta)));
  };

  const emptyList = (): JSX.Element => {
    const current = list();
    if (!current) return <Skeleton />;
    if (current.exchanges.length === 0) {
      const empty = trafficEmptyState(current.availability);
      return (
        <div class="p-3 text-xs text-secondary" data-testid="llm-traffic-empty">
          <p>{empty.message}</p>
          <For each={empty.sources}>{line => <p class="mt-1 text-xs text-muted">{line}</p>}</For>
          <Show when={!empty.noTraffic && current.availability?.reason === 'recording_off'}>
            <p class="mt-2 text-[11px]">
              {format(t({ comment: 'followed by a configuration line' })`Bodies are captured with`)}{' '}
              <code
                dir="ltr"
                class="rounded bg-surface-hover px-1 font-mono"
                data-testid="llm-traffic-config-chip"
              >
                {CAPTURE_SETTING}
              </code>
            </p>
          </Show>
        </div>
      );
    }
    const hidden = allRows().length - filtered().length;
    return (
      <div class="p-3 text-xs text-secondary" data-testid="llm-traffic-empty">
        <p>{noMatchText(props.query, hidden)}</p>
        <button
          type="button"
          class="btn btn-secondary btn-sm mt-2"
          data-testid="llm-traffic-clear-filter"
          onClick={() => props.onQuery('')}
        >
          {format(t`Clear filter`)}
        </button>
      </div>
    );
  };

  const metadataOnly = () => !!list() && !list()!.captured && list()!.exchanges.length > 0;
  const listShare = () => (maximized() ? 0 : share());

  return (
    <div
      ref={root}
      class="relative flex h-full min-h-0 flex-col bg-surface-section text-primary"
      data-testid="llm-traffic-view"
      data-layout={stacked() ? 'stacked' : 'side-by-side'}
      onKeyDown={keydown}
    >
      <TrafficToolbar
        query={props.query}
        onQuery={props.onQuery}
        language={language()}
        live={props.live}
        follow={props.follow}
        onFollow={props.onFollow}
        harUrl={props.harUrl}
        jsonlUrl={props.jsonlUrl}
        hiddenColumns={new Set(prefs().hidden)}
        onToggleColumn={column => {
          const hidden = new Set(prefs().hidden);
          if (hidden.has(column)) hidden.delete(column);
          else hidden.add(column);
          updatePrefs({ hidden: [...hidden] });
        }}
        absoluteTime={prefs().absoluteTime}
        onToggleTime={() => updatePrefs({ absoluteTime: !prefs().absoluteTime })}
        inputRef={input => (filterInput = input)}
      />
      <Show when={metadataOnly()}>
        <p
          class="flex-none border-b border-bdr-subtle bg-brand/10 px-2 py-0.5 text-[11px] text-secondary"
          role="note"
          data-testid="llm-traffic-metadata-only"
        >
          {list()!.availability?.reason === 'proxy_metadata_only'
            ? list()!.availability?.detail
            : format(
                t`Metadata only: request and response bodies were not captured for this session.`,
              )}
        </p>
      </Show>
      <Show when={list()?.capReached}>
        {cap => (
          <p
            class="flex-none border-b border-bdr-subtle bg-status-warning/10 px-2 py-0.5 text-[11px]"
            role="note"
          >
            {capReachedText(cap().maxBytes)}
          </p>
        )}
      </Show>
      <Show when={tunnelPanel(list()?.tunnels)}>
        {panel => (
          <details
            class="flex-none border-b border-bdr-subtle px-2 py-0.5 text-[11px]"
            data-testid="llm-traffic-tunnels"
          >
            <summary class="cursor-pointer text-secondary">
              {connectionsText(panel().opened, panel().refused)}
            </summary>
            <ul
              class="max-h-40 overflow-auto font-mono"
              aria-label={format(t`Connections`)}
              dir="ltr"
            >
              <For each={panel().rows}>
                {tunnel => (
                  <li class={tunnel.refused ? 'text-status-error-text' : 'text-muted'}>
                    {tunnel.method} {tunnel.target} → {tunnel.status}
                    {tunnel.code ? ` ${tunnel.code}` : ''}
                    {tunnel.cause ? `: ${tunnel.cause}` : ''}
                    {tunnel.detail ? ` (${tunnel.detail})` : ''}
                  </li>
                )}
              </For>
            </ul>
          </details>
        )}
      </Show>
      <Show
        when={!props.loadError}
        fallback={
          <div
            class="m-2 flex items-center gap-2 rounded-md border border-status-error/40 bg-status-error-bg px-3 py-2 text-xs text-status-error-text"
            role="alert"
            data-testid="llm-traffic-load-error"
          >
            <span aria-hidden="true">⚠</span>
            <span>{loadErrorText(props.loadError ?? '')}</span>
            <button
              type="button"
              class="btn btn-secondary btn-sm ms-auto"
              onClick={() => props.onRetryLoad()}
            >
              {format(t`Retry`)}
            </button>
          </div>
        }
      >
        <div class={`flex min-h-0 flex-1 ${stacked() ? 'flex-col' : 'flex-row'}`}>
          <Show when={!maximized()}>
            <div
              class="relative flex min-h-0 min-w-0 flex-col"
              style={
                stacked()
                  ? {
                      height: `${Math.max(5 * ROW_HEIGHT + 60, (height() - TOOLBAR_PX) * listShare())}px`,
                    }
                  : { width: `${listShare() * 100}%`, 'min-width': '360px' }
              }
              data-testid="llm-traffic-list"
            >
              <TrafficTable
                rows={rows()}
                cells={cells()}
                columns={columns()}
                sort={sort()}
                onSort={column => setSort(nextSort(sort(), column))}
                selectedId={props.selectedId}
                related={related()}
                origin={origin()}
                absoluteTime={prefs().absoluteTime}
                onToggleTime={() => updatePrefs({ absoluteTime: !prefs().absoluteTime })}
                utc={utc()}
                onSelect={id => props.onSelect(id)}
                onContextMenu={hasMoments() ? (id, at) => setRowMenu({ id, at }) : undefined}
                ref={el => {
                  listScroller = el;
                  el.tabIndex = 0;
                  el.setAttribute('aria-label', format(t`Exchanges (j/k to move)`));
                }}
                onScroll={atBottom => {
                  if (props.live && !atBottom && props.follow) props.onFollow(false);
                }}
                empty={emptyList()}
              />
              <Show when={props.live && !props.follow && props.newCount > 0}>
                <button
                  type="button"
                  class="absolute bottom-8 start-1/2 -translate-x-1/2 rtl:translate-x-1/2 rounded-full bg-brand px-3 py-1 text-xs font-medium text-on-brand shadow"
                  data-testid="llm-traffic-new-pill"
                  onClick={() => props.onFollow(true)}
                >
                  {newPillText(props.newCount)}
                </button>
              </Show>
              <TrafficFooter totals={totals()} line={totalsLine(totals())} />
            </div>
            <div
              role="separator"
              aria-orientation={stacked() ? 'horizontal' : 'vertical'}
              aria-label={format(t`Resize the list and the detail`)}
              aria-valuenow={Math.round(share() * 100)}
              aria-valuemin={20}
              aria-valuemax={80}
              tabindex="0"
              class={`relative flex flex-none items-center justify-center before:absolute before:bg-bdr-subtle hover:bg-brand/30 focus-visible:bg-brand/40 focus:outline-none ${stacked() ? 'h-1.5 cursor-row-resize before:inset-x-0 before:top-1/2 before:h-px' : 'w-1.5 cursor-col-resize before:inset-y-0 before:start-1/2 before:w-px'}`}
              data-testid="llm-traffic-splitter"
              onPointerDown={startDrag}
              onKeyDown={splitterKeys}
            >
              {/* A 1 px line like the panel borders, in a 6 px hit area, and
                  the grip (VIEW-20): >= 3:1, so the splitter reads as one. */}
              <span
                class={`pointer-events-none relative rounded-full bg-bdr-interactive ${stacked() ? 'h-[3px] w-6' : 'h-6 w-[3px]'}`}
                aria-hidden="true"
              />
            </div>
          </Show>
          <Show when={rowMenu() && listScroller ? rowMenu() : undefined}>
            {menu => (
              <PopupMenu
                anchor={listScroller!}
                at={menu().at}
                onClose={() => setRowMenu(undefined)}
                label={exchangeMenuLabel(
                  allRows().find(row => row.summary.id === menu().id)?.summary.seq,
                )}
                testId="llm-traffic-row-menu"
              >
                <Show when={props.onGui}>
                  <MenuItem
                    testId="llm-traffic-row-menu-gui"
                    hint={keyLabel('gui')}
                    onSelect={() => {
                      const at = momentOf(menu().id);
                      setRowMenu(undefined);
                      if (at !== undefined) props.onGui?.(at);
                    }}
                  >
                    {format(t`Show in GUI feed`)}
                  </MenuItem>
                </Show>
                <Show when={props.onTui}>
                  <MenuItem
                    testId="llm-traffic-row-menu-tui"
                    hint={keyLabel('tui')}
                    onSelect={() => {
                      const at = momentOf(menu().id);
                      setRowMenu(undefined);
                      if (at !== undefined) props.onTui?.(at);
                    }}
                  >
                    {format(t`Show in TUI at this moment`)}
                  </MenuItem>
                </Show>
              </PopupMenu>
            )}
          </Show>
          <div ref={detailPane} class="min-h-0 min-w-0 flex-1">
            <ExchangeDetail
              detail={props.detail}
              previous={props.previous}
              compare={props.compare}
              compareLoading={props.compareLoading}
              comparePicked={props.comparePicked}
              onCompare={props.onCompare}
              loading={props.detailLoading}
              error={props.detailError}
              onRetry={props.onRetryDetail}
              row={selectedRow()}
              rows={allRows()}
              tab={tab()}
              onTab={setTab}
              utc={utc()}
              onOpenExchange={id => props.onSelect(id)}
              onCopy={kind => props.detail && props.onCopy(kind, props.detail)}
              copyOpen={copyOpen()}
              onCopyOpen={setCopyOpen}
              maximized={maximized()}
              onMaximize={() => setMaximized(value => !value)}
              position={position()}
              onStep={by => step(by)}
            />
          </div>
        </div>
      </Show>
    </div>
  );
}
