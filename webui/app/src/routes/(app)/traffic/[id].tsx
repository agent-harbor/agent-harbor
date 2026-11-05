/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/traffic/{sessionId}` — the session's LLM traffic
 * (`specs/LLM-Traffic-Visualizer.md` § "WebUI page").
 *
 * Owns the data and the state: the full exchange list (non-inference traffic
 * included, so the page filters locally), the server's body search for `q`,
 * the selected exchange's detail, and the live stream while the session runs.
 * The filters and the selection live in the URL query, so a view can be
 * bookmarked. The presentation is `LlmTrafficView`.
 */

import { createEffect, createResource, createSignal, on, onCleanup, onMount, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { useParams, useSearchParams } from '@solidjs/router';

import {
  LLM_TRAFFIC_SSE_EVENTS,
  type LlmTrafficCapNotice,
  type LlmTrafficExchangeSummary,
  type LlmTrafficList,
  type LlmTrafficThread,
} from '@agent-harbor/rest-client';
import { apiClient } from '~/lib/api';
import { LlmTrafficView } from '~/components/llm-traffic/LlmTrafficView';
import {
  exchangeChanged,
  readUrlState,
  serverSearchFilter,
  upsertExchange,
  visibleExchanges,
  writeUrlState,
  type TrafficPageFilter,
  type TrafficSearchResult,
} from '~/viewmodel/llm-traffic-vm';

/** How long typing pauses before the body search runs. */
const SEARCH_DEBOUNCE_MS = 300;

export default function LlmTrafficPage() {
  const params = useParams();
  const sessionId = () => params['id'] ?? '';
  const [searchParams, setSearchParams] = useSearchParams();
  const urlState = () => readUrlState(searchParams);

  const [list, setList] = createSignal<LlmTrafficList | undefined>();
  const [loadError, setLoadError] = createSignal<string | undefined>();
  const [qMatches, setQMatches] = createSignal<TrafficSearchResult | null>(null);
  const [live, setLive] = createSignal(false);
  // Bumped when the selected exchange changes live, to refetch its detail.
  const [detailVersion, setDetailVersion] = createSignal(0);

  createEffect(
    on(sessionId, id => {
      setList(undefined);
      setLoadError(undefined);
      if (!id) return;
      apiClient
        .getLlmTraffic(id, { inference: false })
        .then(result => setList(result))
        .catch((error: unknown) =>
          setLoadError(error instanceof Error ? error.message : String(error)),
        );
    }),
  );

  // The live stream (browser only). A fresh snapshot replaces everything.
  onMount(() => {
    if (typeof EventSource === 'undefined') return;
    let source: EventSource | undefined;
    createEffect(
      on(sessionId, id => {
        source?.close();
        if (!id) return;
        source = new EventSource(apiClient.llmTrafficStreamUrl(id));
        source.onopen = () => setLive(true);
        source.onerror = () => setLive(false);
        source.addEventListener(LLM_TRAFFIC_SSE_EVENTS.snapshot, event => {
          setList(JSON.parse((event as MessageEvent<string>).data) as LlmTrafficList);
        });
        source.addEventListener(LLM_TRAFFIC_SSE_EVENTS.exchange, event => {
          const summary = JSON.parse(
            (event as MessageEvent<string>).data,
          ) as LlmTrafficExchangeSummary;
          const previous = list()?.exchanges.find(existing => existing.id === summary.id);
          setList(current => (current ? upsertExchange(current, summary) : current));
          // An update arrives per stored chunk; the detail is refetched only
          // when the selected exchange gained content or changed state.
          if (summary.id === selectedId() && exchangeChanged(previous, summary)) {
            setDetailVersion(version => version + 1);
          }
        });
        // The session ended: stop, rather than let EventSource reconnect.
        source.addEventListener(LLM_TRAFFIC_SSE_EVENTS.end, () => {
          source?.close();
          setLive(false);
        });
        source.addEventListener(LLM_TRAFFIC_SSE_EVENTS.threads, event => {
          const threads = JSON.parse((event as MessageEvent<string>).data) as LlmTrafficThread[];
          setList(current => (current ? { ...current, threads } : current));
        });
        source.addEventListener(LLM_TRAFFIC_SSE_EVENTS.capReached, event => {
          const capReached = JSON.parse(
            (event as MessageEvent<string>).data,
          ) as LlmTrafficCapNotice;
          setList(current => (current ? { ...current, capReached } : current));
        });
      }),
    );
    onCleanup(() => source?.close());
  });

  // The body search, debounced.
  createEffect(
    on(
      () => [sessionId(), urlState().filter.q] as const,
      ([id, q]) => {
        if (!q.trim()) {
          setQMatches(null);
          return;
        }
        // A newer search (or leaving the page) makes this one's answer stale.
        let stale = false;
        const timer = setTimeout(() => {
          const searched = new Set<string>(list()?.exchanges.map(summary => summary.id) ?? []);
          apiClient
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

  const data = () => {
    const current = list();
    return current ? { list: current, qMatches: qMatches() } : undefined;
  };

  // The selection: the URL's, else the newest visible exchange (followed
  // live until the user picks one).
  const selectedId = () => {
    const explicit = urlState().selected;
    if (explicit) return explicit;
    const current = data();
    if (!current) return undefined;
    const visible = visibleExchanges(current, urlState().filter);
    return visible[visible.length - 1]?.id;
  };

  const [detail] = createResource(
    () => {
      const id = selectedId();
      return id ? ([sessionId(), id, detailVersion()] as const) : undefined;
    },
    ([session, exchange]) => apiClient.getLlmTrafficExchange(session, exchange),
  );

  const setFilter = (filter: TrafficPageFilter) =>
    setSearchParams(writeUrlState({ filter, selected: urlState().selected }), { replace: true });
  const select = (id: string) =>
    setSearchParams(writeUrlState({ filter: urlState().filter, selected: id }));

  return (
    <>
      <Title>LLM Traffic</Title>
      <Show
        when={data()}
        fallback={
          <div class="flex h-full items-center justify-center bg-surface-page text-sm text-muted">
            {loadError() ?? 'Loading LLM traffic…'}
          </div>
        }
      >
        {current => (
          <LlmTrafficView
            sessionId={sessionId()}
            data={current()}
            filter={urlState().filter}
            selectedId={selectedId()}
            detail={detail.error ? undefined : detail()}
            detailError={detail.error ? String(detail.error) : undefined}
            live={live()}
            harUrl={apiClient.llmTrafficExportUrl(sessionId(), 'har')}
            jsonlUrl={apiClient.llmTrafficExportUrl(sessionId(), 'jsonl')}
            onFilter={setFilter}
            onSelect={select}
            loadTerminal={atMs => apiClient.getTerminalAt(sessionId(), atMs)}
          />
        )}
      </Show>
    </>
  );
}
