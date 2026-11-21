/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM traffic view model (specs/LLM-Traffic-Visualizer.md § "WebUI
 * redesign: the RAW LLM view"), shared by the `/traffic/{id}` page and the
 * task page's RAW LLM view (TDP-AREQ24). It owns the data: the full exchange
 * list (non-inference traffic included, so the view filters locally), the
 * server's body search for the query's `body:` terms, the details (fetched on
 * selection, kept in an LRU and prefetched for the neighbours, LTV-AREQ5),
 * the live stream and the Follow state (LTV-AREQ8). It reaches the server
 * only through `LlmTrafficServices`. Where the query and the selection are
 * kept is the host's: the page keeps them in its URL (`?q=…&x=…`).
 */

import {
  createEffect,
  createMemo,
  createResource,
  createSignal,
  on,
  onCleanup,
  type Accessor,
  type Resource,
} from 'solid-js';

import type { LlmTrafficExchangeDetail, LlmTrafficList } from '@agent-harbor/rest-client';

import type { LlmTrafficServices } from '../components/llm-traffic/llm-traffic-services';
import {
  bodySearchOf,
  parseTrafficQuery,
  rowMatches,
  trafficRows,
  type TrafficRow,
} from './llm-traffic-table';
import {
  exchangeChanged,
  serverSearchFilter,
  upsertExchange,
  type TrafficSearchResult,
  type TrafficUrlState,
} from './llm-traffic-vm';

/** How long typing pauses before the body search runs. */
const SEARCH_DEBOUNCE_MS = 300;
/** How many details the view keeps. */
export const DETAIL_CACHE_SIZE = 24;

/** Where the query and the selection are kept. */
export interface TrafficStateStore {
  read(): TrafficUrlState;
  write(next: TrafficUrlState, options?: { replace?: boolean }): void;
}

/** A store in memory (tests; a host without a URL). */
export function createMemoryTrafficStateStore(): TrafficStateStore {
  const [state, setState] = createSignal<TrafficUrlState>({ query: '', selected: undefined });
  return { read: state, write: next => setState(next) };
}

/**
 * A least-recently-used cache of details, by exchange id. A detail is
 * dropped when its exchange changes live.
 */
export class DetailCache {
  private entries = new Map<string, Promise<LlmTrafficExchangeDetail>>();
  constructor(private readonly size = DETAIL_CACHE_SIZE) {}

  get(
    id: string,
    load: () => Promise<LlmTrafficExchangeDetail>,
  ): Promise<LlmTrafficExchangeDetail> {
    const hit = this.entries.get(id);
    if (hit) {
      this.entries.delete(id);
      this.entries.set(id, hit);
      return hit;
    }
    const loading = load();
    // A failed read is not kept: Retry reads again.
    loading.catch(() => {
      if (this.entries.get(id) === loading) this.entries.delete(id);
    });
    this.entries.set(id, loading);
    while (this.entries.size > this.size) {
      const oldest = this.entries.keys().next().value;
      if (oldest === undefined) break;
      this.entries.delete(oldest);
    }
    return loading;
  }

  has(id: string): boolean {
    return this.entries.has(id);
  }

  drop(id: string): void {
    this.entries.delete(id);
  }

  clear(): void {
    this.entries.clear();
  }

  keys(): string[] {
    return [...this.entries.keys()];
  }
}

export interface LlmTrafficPageVM {
  sessionId: Accessor<string>;
  /** The list; `undefined` while loading. */
  list: Accessor<LlmTrafficList | undefined>;
  /** The body search's matches. */
  qMatches: Accessor<TrafficSearchResult | null>;
  loadError: Accessor<string | undefined>;
  retryLoad(): void;
  query: Accessor<string>;
  setQuery(query: string): void;
  /** The rows the query keeps, in time order. */
  visible: Accessor<TrafficRow[]>;
  selectedId: Accessor<string | undefined>;
  detail: Resource<LlmTrafficExchangeDetail>;
  retryDetail(): void;
  /** The previous request of the selected exchange's thread. */
  previous: Resource<LlmTrafficExchangeDetail>;
  /** The Diff tab's other exchange: picked, else the previous of the thread. */
  compare: Resource<LlmTrafficExchangeDetail>;
  comparePicked: Accessor<boolean>;
  setCompare(id: string | undefined): void;
  live: Accessor<boolean>;
  follow: Accessor<boolean>;
  setFollow(follow: boolean): void;
  /** Exchanges that arrived while not following. */
  newCount: Accessor<number>;
  harUrl: Accessor<string>;
  jsonlUrl: Accessor<string>;
  select(id: string): void;
  /**
   * Selects the last exchange started at or before `ms` (the activity strip's
   * seek and the TUI's playback time, LTV-AREQ7); the first when every one
   * starts later. Does nothing before the list has loaded.
   */
  selectAt(ms: number): void;
  /** The ids whose details are cached (tests). */
  cachedIds(): string[];
}

/** Call inside a reactive owner (a component or `createRoot`). */
export function createLlmTrafficPageVM(
  services: LlmTrafficServices,
  sessionId: Accessor<string>,
  store: TrafficStateStore,
): LlmTrafficPageVM {
  const [list, setList] = createSignal<LlmTrafficList | undefined>();
  const [loadError, setLoadError] = createSignal<string | undefined>();
  const [reload, setReload] = createSignal(0);
  const [qMatches, setQMatches] = createSignal<TrafficSearchResult | null>(null);
  const [live, setLive] = createSignal(false);
  const [follow, setFollowSignal] = createSignal(true);
  const [seen, setSeen] = createSignal<number | undefined>();
  const [compareId, setCompareId] = createSignal<string | undefined>();
  // Bumped when a detail must be read again (a live change, a Retry).
  const [detailVersion, setDetailVersion] = createSignal(0);
  const cache = new DetailCache();
  const state = () => store.read();

  createEffect(
    on([sessionId, reload] as const, ([id]) => {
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
        // Another session (or a reload) reads its details afresh.
        cache.clear();
      });
    }),
  );

  const query = createMemo(() => parseTrafficQuery(state().query));
  const rows = createMemo(() => trafficRows(list()?.exchanges ?? [], list()?.threads ?? []));
  const visible = createMemo(() => rows().filter(row => rowMatches(row, query(), qMatches())));

  // The selection: the store's; else, and while following a live session,
  // the newest visible exchange.
  const selectedId = (): string | undefined => {
    const explicit = state().selected;
    const newest = visible()[visible().length - 1]?.summary.id;
    if (live() && follow()) return newest ?? explicit;
    return explicit ?? newest;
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
          // An update arrives per stored chunk; a detail is read again only
          // when its exchange gained content or changed state.
          if (exchangeChanged(previous, summary)) {
            cache.drop(summary.id);
            if (summary.id === selectedId()) setDetailVersion(version => version + 1);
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

  // The body search (`body:` terms), debounced.
  createEffect(
    on(
      () => [sessionId(), bodySearchOf(query())] as const,
      ([id, q]) => {
        if (!q) {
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

  const load = (id: string) => cache.get(id, () => services.getLlmTrafficExchange(sessionId(), id));

  const [detail] = createResource(
    () => {
      const id = selectedId();
      return id ? ([sessionId(), id, detailVersion()] as const) : undefined;
    },
    ([, id]) => load(id),
  );

  const selectedRow = () => rows().find(row => row.summary.id === selectedId());

  // The neighbours are read ahead, so j/k shows them at once (LTV-AREQ5).
  createEffect(
    on(selectedId, id => {
      if (!id) return;
      const all = visible();
      const at = all.findIndex(row => row.summary.id === id);
      const timer = setTimeout(() => {
        for (const neighbour of [all[at + 1], all[at - 1]]) {
          if (neighbour && !cache.has(neighbour.summary.id))
            void load(neighbour.summary.id).catch(() => undefined);
        }
      }, 150);
      onCleanup(() => clearTimeout(timer));
    }),
  );

  const [previous] = createResource(
    () => {
      const row = selectedRow();
      // The server's delta makes the previous detail unneeded for the Turn tab.
      if (!row?.previousId || row.summary.promptDelta) return undefined;
      return [sessionId(), row.previousId] as const;
    },
    ([, id]) => load(id),
  );

  const [compare] = createResource(
    () => {
      const id = compareId() ?? selectedRow()?.previousId;
      return id ? ([sessionId(), id] as const) : undefined;
    },
    ([, id]) => load(id),
  );
  // A new selection compares with its own thread's previous request again.
  createEffect(on(selectedId, () => setCompareId(undefined), { defer: true }));

  const setFollow = (next: boolean) => {
    setFollowSignal(next);
    setSeen(next ? undefined : visible().length);
    if (next) store.write({ query: state().query, selected: undefined }, { replace: true });
  };

  return {
    sessionId,
    list,
    qMatches,
    loadError,
    retryLoad: () => setReload(n => n + 1),
    query: () => state().query,
    setQuery: next => store.write({ query: next, selected: state().selected }, { replace: true }),
    visible,
    selectedId,
    detail,
    retryDetail: () => {
      const id = selectedId();
      if (id) cache.drop(id);
      setDetailVersion(version => version + 1);
    },
    previous,
    compare,
    comparePicked: () => compareId() !== undefined,
    setCompare: setCompareId,
    live,
    follow,
    setFollow,
    newCount: () => {
      const at = seen();
      return at === undefined ? 0 : Math.max(0, visible().length - at);
    },
    harUrl: () => services.exportUrl(sessionId(), 'har'),
    jsonlUrl: () => services.exportUrl(sessionId(), 'jsonl'),
    select: id => {
      // Picking an exchange in a live session stops following it.
      if (live() && follow()) {
        setFollowSignal(false);
        setSeen(visible().length);
      }
      store.write({ query: state().query, selected: id });
    },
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
      if (chosen && live() && follow()) setFollowSignal(false);
      if (chosen && chosen !== state().selected) {
        store.write({ query: state().query, selected: chosen }, { replace: true });
      }
    },
    cachedIds: () => cache.keys(),
  };
}
