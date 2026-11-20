/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM traffic view model (specs/LLM-Traffic-Visualizer.md § "WebUI page"),
 * shared by the `/traffic/{id}` page and the task page's RAW LLM view
 * (TDP-AREQ24). It owns the data: the full exchange list (non-inference
 * traffic included, so the view filters locally), the server's body search
 * for `q`, the selected exchange's detail and the live stream. It reaches the
 * server only through `LlmTrafficServices`. Where the filters and the
 * selection are kept is the host's: the page keeps them in its URL, the RAW
 * LLM view in memory.
 */

import {
  createEffect,
  createResource,
  createSignal,
  on,
  onCleanup,
  type Accessor,
  type Resource,
} from 'solid-js';

import type {
  LlmTrafficExchangeDetail,
  LlmTrafficList,
  TerminalAtMoment,
} from '@agent-harbor/rest-client';

import type { LlmTrafficServices } from '../components/llm-traffic/llm-traffic-services';
import {
  EMPTY_FILTER,
  exchangeChanged,
  serverSearchFilter,
  upsertExchange,
  visibleExchanges,
  type TrafficPageData,
  type TrafficPageFilter,
  type TrafficSearchResult,
  type TrafficUrlState,
} from './llm-traffic-vm';

/** How long typing pauses before the body search runs. */
const SEARCH_DEBOUNCE_MS = 300;

/** Where the filters and the selection are kept. */
export interface TrafficStateStore {
  read(): TrafficUrlState;
  write(next: TrafficUrlState, options?: { replace?: boolean }): void;
}

/** A store in memory (the RAW LLM view: kept while the viewer switches views, not in the URL). */
export function createMemoryTrafficStateStore(): TrafficStateStore {
  const [state, setState] = createSignal<TrafficUrlState>({
    filter: EMPTY_FILTER,
    selected: undefined,
  });
  return { read: state, write: next => setState(next) };
}

export interface LlmTrafficPageVM {
  sessionId: Accessor<string>;
  /** The list and the body search's matches; `undefined` while loading. */
  data: Accessor<TrafficPageData | undefined>;
  loadError: Accessor<string | undefined>;
  filter: Accessor<TrafficPageFilter>;
  selectedId: Accessor<string | undefined>;
  detail: Resource<LlmTrafficExchangeDetail>;
  live: Accessor<boolean>;
  harUrl: Accessor<string>;
  jsonlUrl: Accessor<string>;
  setFilter(filter: TrafficPageFilter): void;
  select(id: string): void;
  /**
   * Selects the last exchange started at or before `ms` (the activity strip's
   * seek, TDP-AREQ7); the first when every one starts later. Does nothing
   * before the list has loaded.
   */
  selectAt(ms: number): void;
  /** The terminal at a moment; absent: the detail's Terminal tab is empty. */
  loadTerminal?: (atMs: number) => Promise<TerminalAtMoment>;
}

/** Call inside a reactive owner (a component or `createRoot`). */
export function createLlmTrafficPageVM(
  services: LlmTrafficServices,
  sessionId: Accessor<string>,
  store: TrafficStateStore,
): LlmTrafficPageVM {
  const [list, setList] = createSignal<LlmTrafficList | undefined>();
  const [loadError, setLoadError] = createSignal<string | undefined>();
  const [qMatches, setQMatches] = createSignal<TrafficSearchResult | null>(null);
  const [live, setLive] = createSignal(false);
  // Bumped when the selected exchange changes live, to refetch its detail.
  const [detailVersion, setDetailVersion] = createSignal(0);
  const state = () => store.read();

  createEffect(
    on(sessionId, id => {
      setList(undefined);
      setLoadError(undefined);
      if (!id) return;
      let stale = false;
      services
        .getLlmTraffic(id, { inference: false })
        .then(result => {
          if (!stale) setList(result);
        })
        .catch((error: unknown) => {
          if (!stale) setLoadError(error instanceof Error ? error.message : String(error));
        });
      onCleanup(() => {
        stale = true;
      });
    }),
  );

  const data = (): TrafficPageData | undefined => {
    const current = list();
    return current ? { list: current, qMatches: qMatches() } : undefined;
  };

  // The selection: the store's, else the newest visible exchange (followed
  // live until the viewer picks one).
  const selectedId = (): string | undefined => {
    const explicit = state().selected;
    if (explicit) return explicit;
    const current = data();
    if (!current) return undefined;
    const visible = visibleExchanges(current, state().filter);
    return visible[visible.length - 1]?.id;
  };

  // The live stream. A fresh snapshot replaces everything.
  createEffect(
    on(sessionId, id => {
      if (!id || !services.openStream) return;
      const close = services.openStream(id, {
        onLive: setLive,
        onSnapshot: setList,
        onExchange: summary => {
          const previous = list()?.exchanges.find(existing => existing.id === summary.id);
          setList(current => (current ? upsertExchange(current, summary) : current));
          // An update arrives per stored chunk; the detail is refetched only
          // when the selected exchange gained content or changed state.
          if (summary.id === selectedId() && exchangeChanged(previous, summary)) {
            setDetailVersion(version => version + 1);
          }
        },
        onThreads: threads => setList(current => (current ? { ...current, threads } : current)),
        onCapReached: capReached =>
          setList(current => (current ? { ...current, capReached } : current)),
        onEnd: () => setLive(false),
      });
      onCleanup(() => {
        close();
        setLive(false);
      });
    }),
  );

  // The body search, debounced.
  createEffect(
    on(
      () => [sessionId(), state().filter.q] as const,
      ([id, q]) => {
        if (!q.trim()) {
          setQMatches(null);
          return;
        }
        // A newer search (or leaving) makes this one's answer stale.
        let stale = false;
        const timer = setTimeout(() => {
          const searched = new Set<string>(list()?.exchanges.map(summary => summary.id) ?? []);
          services
            .getLlmTraffic(id, serverSearchFilter(q))
            .then(result => {
              if (stale) return;
              setQMatches({
                matched: new Set<string>(result.exchanges.map(summary => summary.id)),
                searched,
              });
            })
            .catch(() => {
              if (!stale) setQMatches({ matched: new Set<string>(), searched });
            });
        }, SEARCH_DEBOUNCE_MS);
        onCleanup(() => {
          stale = true;
          clearTimeout(timer);
        });
      },
    ),
  );

  const [detail] = createResource(
    () => {
      const id = selectedId();
      return id ? ([sessionId(), id, detailVersion()] as const) : undefined;
    },
    ([session, exchange]) => services.getLlmTrafficExchange(session, exchange),
  );

  const getTerminalAt = services.getTerminalAt;
  return {
    sessionId,
    data,
    loadError,
    filter: () => state().filter,
    selectedId,
    detail,
    live,
    harUrl: () => services.exportUrl(sessionId(), 'har'),
    jsonlUrl: () => services.exportUrl(sessionId(), 'jsonl'),
    setFilter: filter => store.write({ filter, selected: state().selected }, { replace: true }),
    select: id => store.write({ filter: state().filter, selected: id }),
    selectAt: ms => {
      let before: { id: string; at: number } | undefined;
      let first: { id: string; at: number } | undefined;
      for (const exchange of list()?.exchanges ?? []) {
        const at = exchange.startedAtMs;
        if (at === undefined) continue;
        if (at <= ms && (!before || at >= before.at)) before = { id: exchange.id, at };
        if (!first || at < first.at) first = { id: exchange.id, at };
      }
      const chosen = (before ?? first)?.id;
      if (chosen && chosen !== state().selected) {
        store.write({ filter: state().filter, selected: chosen }, { replace: true });
      }
    },
    ...(getTerminalAt ? { loadTerminal: (atMs: number) => getTerminalAt(sessionId(), atMs) } : {}),
  };
}
