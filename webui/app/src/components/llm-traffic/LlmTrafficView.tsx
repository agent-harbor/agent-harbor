/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM traffic page's presentation (`specs/LLM-Traffic-Visualizer.md`
 * § "WebUI page"): the toolbar, the conversation list with its lane gutter,
 * and the selected exchange's detail with its four tabs. Stateless apart from
 * which sections are open and which tab shows; the route owns the data, the
 * filters and the selection.
 */

import { createMemo, createResource, createSignal, For, Show, type JSX } from 'solid-js';
import { modelLabel, modelTooltip } from '@agent-harbor/webui-shared/lib/model-display-name';

import type {
  LlmTrafficExchangeDetail,
  LlmTrafficExchangeSummary,
  LlmTrafficPart,
  LlmTrafficThread,
  TerminalAtMoment,
} from '@agent-harbor/rest-client';
import {
  conversationSections,
  formatClock,
  formatDuration,
  formatTokens,
  laneCells,
  modelsOf,
  partBody,
  responseFacts,
  stateLabel,
  timelineHref,
  trafficEmptyState,
  tunnelPanel,
  visibleExchanges,
  type ConversationSection,
  type LaneCell,
  type TrafficPageData,
  type TrafficPageFilter,
} from '~/viewmodel/llm-traffic-vm';

export interface LlmTrafficViewProps {
  sessionId: string;
  data: TrafficPageData;
  filter: TrafficPageFilter;
  selectedId: string | undefined;
  detail: LlmTrafficExchangeDetail | undefined;
  detailError?: string | undefined;
  live: boolean;
  /** Show times in UTC (tests); the viewer's zone otherwise. */
  utc?: boolean;
  harUrl: string;
  jsonlUrl: string;
  onFilter: (filter: TrafficPageFilter) => void;
  onSelect: (id: string) => void;
  /** Reads the terminal recording at a moment; the Terminal tab is empty without it. */
  loadTerminal?: TerminalLoader;
}

/** Lane colours, cycled (the terminal view uses the same order). */
const LANE_COLORS = ['#06b6d4', '#d946ef', '#eab308', '#22c55e', '#3b82f6', '#f87171'];

function laneColor(lane: number): string {
  return LANE_COLORS[lane % LANE_COLORS.length]!;
}

/** One row's lane gutter, drawn as an inline SVG of fixed-width columns. */
function LaneGutter(props: { cells: LaneCell[] }): JSX.Element {
  const width = () => Math.max(1, props.cells.length) * 14;
  return (
    <svg
      width={width()}
      height="28"
      viewBox={`0 0 ${width()} 28`}
      class="shrink-0"
      aria-hidden="true"
      data-lanes={props.cells.map(cell => cell.glyph).join(',')}
    >
      <For each={props.cells}>
        {(cell, index) => {
          const x = () => index() * 14 + 7;
          const color = laneColor(cell.lane);
          return (
            <>
              <Show when={cell.glyph === 'rail' || cell.glyph === 'dot'}>
                <line
                  x1={x()}
                  y1="0"
                  x2={x()}
                  y2="28"
                  stroke={color}
                  stroke-width="2"
                  opacity="0.7"
                />
              </Show>
              <Show when={cell.glyph === 'fork'}>
                <path
                  d={`M ${x() - 14} 14 Q ${x()} 14 ${x()} 28`}
                  stroke={color}
                  stroke-width="2"
                  fill="none"
                />
              </Show>
              <Show when={cell.glyph === 'join'}>
                <path
                  d={`M ${x()} 0 Q ${x()} 14 ${x() - 14} 14`}
                  stroke={color}
                  stroke-width="2"
                  fill="none"
                />
              </Show>
              <Show when={cell.glyph === 'dot'}>
                <circle cx={x()} cy="14" r="4.5" fill={color} />
              </Show>
            </>
          );
        }}
      </For>
    </svg>
  );
}

function stateClass(summary: LlmTrafficExchangeSummary): string {
  switch (summary.state) {
    case 'complete':
      return 'text-secondary';
    case 'partial':
      return 'text-warning';
    default:
      return 'text-danger';
  }
}

function ExchangeRow(props: {
  summary: LlmTrafficExchangeSummary;
  cells: LaneCell[];
  thread: LlmTrafficThread | undefined;
  selected: boolean;
  utc: boolean;
  onSelect: () => void;
}): JSX.Element {
  const tools = () => (props.summary.toolCalls ?? []).map(call => call.name);
  return (
    <li>
      <button
        type="button"
        class="flex w-full items-center gap-2 px-2 text-left text-xs hover:bg-surface-hover"
        classList={{ 'bg-surface-elevated': props.selected }}
        aria-current={props.selected ? 'true' : undefined}
        data-exchange-id={props.summary.id}
        onClick={() => props.onSelect()}
      >
        <LaneGutter cells={props.cells} />
        <span class="w-24 shrink-0 font-mono text-muted">
          {formatClock(props.summary.startedAtMs, props.utc)}
        </span>
        <span class="w-20 shrink-0 truncate font-semibold">{props.thread?.label ?? '?'}</span>
        <span
          class="w-36 shrink-0 truncate text-secondary"
          title={modelTooltip(props.summary.model)}
          data-testid="llm-traffic-row-model"
        >
          {modelLabel(props.summary.model) || '–'}
        </span>
        <span class={`w-20 shrink-0 ${stateClass(props.summary)}`}>
          {stateLabel(props.summary)}
        </span>
        <span class="w-16 shrink-0 text-right font-mono text-muted">
          {formatDuration(props.summary.durationMs)}
        </span>
        <span class="w-20 shrink-0 text-right font-mono text-muted">
          {formatTokens(props.summary.usage?.inputTokens)}/
          {formatTokens(props.summary.usage?.outputTokens)}
        </span>
        <Show when={tools().length > 0}>
          <span class="shrink-0 rounded bg-surface-inset px-1 font-mono">{tools().join(', ')}</span>
        </Show>
        <span class="truncate text-muted">{props.summary.preview}</span>
      </button>
    </li>
  );
}

function Section(props: { section: ConversationSection }): JSX.Element {
  const [open, setOpen] = createSignal(!props.section.collapsedByDefault);
  const hasBody = () => props.section.body.length > 0;
  return (
    <section
      class="border-b border-bdr"
      data-section={props.section.key}
      data-role={props.section.role}
    >
      <button
        type="button"
        class="flex w-full items-center gap-2 px-3 py-1 text-left text-xs font-semibold hover:bg-surface-hover"
        aria-expanded={hasBody() ? open() : undefined}
        disabled={!hasBody()}
        onClick={() => setOpen(value => !value)}
      >
        <span aria-hidden="true">{hasBody() ? (open() ? '▾' : '▸') : '·'}</span>
        {props.section.title}
      </button>
      <Show when={hasBody() && open()}>
        <pre class="max-h-[32rem] overflow-auto whitespace-pre-wrap break-words px-5 pb-2 font-mono text-xs">
          {props.section.body}
        </pre>
      </Show>
    </section>
  );
}

function PartView(props: { part: LlmTrafficPart | undefined; what: string }): JSX.Element {
  return (
    <Show
      when={props.part}
      fallback={<p class="p-3 text-sm text-muted">No {props.what} was captured.</p>}
    >
      {part => (
        <div class="p-3 text-xs">
          <table class="mb-2 font-mono">
            <tbody>
              <For each={part().headers}>
                {([name, value]) => (
                  <tr>
                    <td class="pr-3 align-top text-muted">{name}</td>
                    <td class="break-all">{value}</td>
                  </tr>
                )}
              </For>
            </tbody>
          </table>
          <Show when={(part().missingChunks ?? []).length > 0}>
            <p class="text-warning">Missing chunks: {(part().missingChunks ?? []).join(', ')}</p>
          </Show>
          <Show when={part().incomplete}>
            <p class="text-danger">Incomplete: the exchange broke off.</p>
          </Show>
          <pre class="whitespace-pre-wrap break-words font-mono" data-testid={`${props.what}-body`}>
            {partBody(part())}
          </pre>
        </div>
      )}
    </Show>
  );
}

type DetailTab = 'conversation' | 'request' | 'response' | 'timing' | 'terminal';

/** Loads the session's terminal as it was at a moment (Unix milliseconds). */
export type TerminalLoader = (atMs: number) => Promise<TerminalAtMoment>;

/** The terminal recording at the exchange's start, read on demand. */
function TerminalAt(props: {
  atMs: number | undefined;
  load: TerminalLoader | undefined;
  utc: boolean;
}): JSX.Element {
  const [terminal] = createResource(
    () => (props.atMs !== undefined && props.load ? props.atMs : undefined),
    atMs => props.load!(atMs),
  );
  return (
    <Show
      when={props.load && props.atMs !== undefined}
      fallback={<p class="p-3 text-sm text-muted">The terminal recording is not available here.</p>}
    >
      <Show
        when={!terminal.error}
        fallback={
          <p class="p-3 text-sm text-danger" role="alert">
            {terminal.error instanceof Error ? terminal.error.message : String(terminal.error)}
          </p>
        }
      >
        <p class="px-3 pt-2 text-xs font-semibold" data-testid="terminal-moment">
          Terminal at {formatClock(props.atMs, props.utc)}
        </p>
        {/* A resource keeps its last value while it refetches: show the
            loading line rather than the previous exchange's terminal. */}
        <Show
          when={!terminal.loading && terminal()}
          fallback={<p class="p-3 text-sm text-muted">Loading the terminal…</p>}
        >
          {loaded => (
            <pre
              class="overflow-auto whitespace-pre p-3 font-mono text-xs"
              data-testid="terminal-grid"
            >
              {(loaded().grid ?? []).join('\n')}
            </pre>
          )}
        </Show>
      </Show>
    </Show>
  );
}

function Detail(props: {
  sessionId: string;
  detail: LlmTrafficExchangeDetail;
  thread: LlmTrafficThread | undefined;
  utc: boolean;
  loadTerminal: TerminalLoader | undefined;
}): JSX.Element {
  const [tab, setTab] = createSignal<DetailTab>('conversation');
  const summary = () => props.detail.summary;
  const sections = createMemo(() => conversationSections(props.detail));
  const tabs: [DetailTab, string][] = [
    ['conversation', 'Conversation'],
    ['request', 'Request'],
    ['response', 'Response'],
    ['timing', 'Timing'],
    ['terminal', 'Terminal'],
  ];
  const timeline = () => timelineHref(props.sessionId, summary());
  return (
    <div class="flex h-full flex-col" data-testid="llm-traffic-detail">
      <div class="flex items-center gap-1 border-b border-bdr px-2" role="tablist">
        <For each={tabs}>
          {([id, label]) => (
            <button
              type="button"
              role="tab"
              aria-selected={tab() === id}
              class="px-2 py-1 text-xs"
              classList={{ 'font-semibold underline': tab() === id }}
              onClick={() => setTab(id)}
            >
              {label}
            </button>
          )}
        </For>
        <span class="flex-1" />
        <Show when={timeline()}>
          {href => (
            <a class="text-xs text-primary underline" href={href()}>
              Show in session timeline
            </a>
          )}
        </Show>
      </div>
      <div class="min-h-0 flex-1 overflow-auto">
        <Show when={tab() === 'conversation'}>
          <For each={sections()}>{section => <Section section={section} />}</For>
          <Show when={responseFacts(props.detail).length > 0}>
            <p class="px-3 py-1 text-xs text-muted">{responseFacts(props.detail).join(' · ')}</p>
          </Show>
        </Show>
        <Show when={tab() === 'request'}>
          <PartView part={props.detail.request} what="request" />
        </Show>
        <Show when={tab() === 'response'}>
          <PartView part={props.detail.response} what="response" />
        </Show>
        <Show when={tab() === 'terminal'}>
          <TerminalAt atMs={summary().startedAtMs} load={props.loadTerminal} utc={props.utc} />
        </Show>
        <Show when={tab() === 'timing'}>
          <dl class="grid grid-cols-[8rem_1fr] gap-x-3 gap-y-1 p-3 font-mono text-xs">
            <dt class="text-muted">exchange</dt>
            <dd>{summary().id}</dd>
            <dt class="text-muted">thread</dt>
            <dd>{props.thread?.label ?? '?'}</dd>
            <dt class="text-muted">started</dt>
            <dd>{formatClock(summary().startedAtMs, props.utc)}</dd>
            <dt class="text-muted">responded</dt>
            <dd>{formatClock(summary().respondedAtMs, props.utc)}</dd>
            <dt class="text-muted">ended</dt>
            <dd>{formatClock(summary().endedAtMs, props.utc)}</dd>
            <dt class="text-muted">duration</dt>
            <dd>{formatDuration(summary().durationMs)}</dd>
            <dt class="text-muted">precision</dt>
            <dd>{summary().timingPrecision}</dd>
            <dt class="text-muted">account</dt>
            <dd>{summary().account ?? '–'}</dd>
            <dt class="text-muted">route</dt>
            <dd>
              {summary().method} {summary().route} ({summary().transport || '–'})
            </dd>
            <dt class="text-muted">tokens</dt>
            <dd>
              in {formatTokens(summary().usage?.inputTokens)} · out{' '}
              {formatTokens(summary().usage?.outputTokens)} · cache read{' '}
              {formatTokens(summary().usage?.cacheReadTokens)} · cache write{' '}
              {formatTokens(summary().usage?.cacheWriteTokens)}
            </dd>
            <dt class="text-muted">redactions</dt>
            <dd>{summary().redactions}</dd>
          </dl>
        </Show>
      </div>
    </div>
  );
}

export function LlmTrafficView(props: LlmTrafficViewProps): JSX.Element {
  const utc = () => props.utc ?? false;
  const visible = createMemo(() => visibleExchanges(props.data, props.filter));
  const cells = createMemo(() => laneCells(visible(), props.data.list.threads));
  const threadById = createMemo(
    () => new Map(props.data.list.threads.map(thread => [thread.id, thread])),
  );
  const models = createMemo(() => modelsOf(props.data.list.exchanges));
  const set = (patch: Partial<TrafficPageFilter>) => props.onFilter({ ...props.filter, ...patch });
  const selectedThread = () =>
    props.detail ? threadById().get(props.detail.summary.threadId) : undefined;

  return (
    <div
      class="flex h-full flex-col bg-surface-section text-primary"
      data-testid="llm-traffic-view"
    >
      <header class="flex flex-wrap items-center gap-2 border-b border-bdr px-3 py-2 text-sm">
        <h1 class="font-semibold">LLM traffic</h1>
        <span class="font-mono text-xs text-muted">{props.sessionId}</span>
        <span class="text-xs text-muted">
          {visible().length}/{props.data.list.exchanges.length} exchanges ·{' '}
          {props.data.list.threads.length} threads
        </span>
        <Show when={props.live}>
          <span class="rounded bg-accent/15 px-1 text-xs">live</span>
        </Show>
        <span class="flex-1" />
        <input
          type="search"
          aria-label="Search requests and responses"
          placeholder="Search bodies…"
          class="rounded border border-bdr bg-surface-card px-2 py-1 text-xs"
          value={props.filter.q}
          onInput={event => set({ q: event.currentTarget.value })}
        />
        <select
          aria-label="Model"
          class="rounded border border-bdr bg-surface-card px-1 py-1 text-xs"
          value={props.filter.model}
          onChange={event => set({ model: event.currentTarget.value })}
        >
          <option value="">All models</option>
          <For each={models()}>
            {model => (
              <option value={model} title={model}>
                {modelLabel(model)}
              </option>
            )}
          </For>
        </select>
        <select
          aria-label="Thread"
          class="rounded border border-bdr bg-surface-card px-1 py-1 text-xs"
          value={props.filter.thread}
          onChange={event => set({ thread: event.currentTarget.value })}
        >
          <option value="">All threads</option>
          <For each={props.data.list.threads}>
            {thread => <option value={thread.id}>{thread.label}</option>}
          </For>
        </select>
        <select
          aria-label="State"
          class="rounded border border-bdr bg-surface-card px-1 py-1 text-xs"
          value={props.filter.state}
          onChange={event =>
            set({ state: event.currentTarget.value as TrafficPageFilter['state'] })
          }
        >
          <option value="">Any state</option>
          <option value="complete">complete</option>
          <option value="incomplete">incomplete</option>
          <option value="error">error</option>
          <option value="partial">partial</option>
        </select>
        <label class="flex items-center gap-1 text-xs">
          <input
            type="checkbox"
            checked={props.filter.errors}
            onChange={event => set({ errors: event.currentTarget.checked })}
          />
          Errors only
        </label>
        <label class="flex items-center gap-1 text-xs">
          <input
            type="checkbox"
            checked={props.filter.all}
            onChange={event => set({ all: event.currentTarget.checked })}
          />
          Non-inference
        </label>
        <a class="text-xs underline" href={props.harUrl} download="">
          HAR
        </a>
        <a class="text-xs underline" href={props.jsonlUrl} download="">
          JSONL
        </a>
      </header>
      <Show when={!props.data.list.captured && props.data.list.exchanges.length > 0}>
        <p class="border-b border-bdr bg-warning/20 px-3 py-1 text-xs" role="note">
          <Show
            when={props.data.list.availability?.reason === 'proxy_metadata_only'}
            fallback={
              <>
                Only call metadata was recorded for this session. Request and response bodies are
                captured with <code>[monitoring] record-llm-traffic-in-ahr = true</code>.
              </>
            }
          >
            {props.data.list.availability?.detail}
          </Show>
        </p>
      </Show>
      <Show when={props.data.list.capReached}>
        {cap => (
          <p class="border-b border-bdr bg-danger/10 px-3 py-1 text-xs" role="note">
            The capture stopped at its limit ({cap().maxBytes} bytes); later exchanges are not
            recorded.
          </p>
        )}
      </Show>
      {/* LTS-AREQ4: the device relay's tunnels, refusals first. */}
      <Show when={tunnelPanel(props.data.list.tunnels)}>
        {panel => (
          <details class="border-b border-bdr px-3 py-1 text-xs" data-testid="llm-traffic-tunnels">
            <summary class="cursor-pointer">
              Connections: {panel().opened} opened, {panel().refused} refused
            </summary>
            <ul class="max-h-40 overflow-auto font-mono" aria-label="Connections">
              <For each={panel().rows}>
                {tunnel => (
                  <li class={tunnel.refused ? 'text-status-error' : 'text-muted'}>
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
      <div class="flex min-h-0 flex-1">
        <ol class="min-w-0 flex-1 overflow-auto border-r border-bdr" aria-label="Exchanges">
          <Show
            when={visible().length > 0}
            fallback={
              <li class="p-3 text-sm text-muted" data-testid="llm-traffic-empty">
                {/* LTS-AREQ1: "none" only when every source was looked in. */}
                <Show
                  when={props.data.list.exchanges.length === 0}
                  fallback={'No exchange matches the filters.'}
                >
                  <p>{trafficEmptyState(props.data.list.availability).message}</p>
                  <For each={trafficEmptyState(props.data.list.availability).sources}>
                    {line => <p class="mt-1 text-xs">{line}</p>}
                  </For>
                </Show>
              </li>
            }
          >
            <For each={visible()}>
              {(summary, row) => (
                <ExchangeRow
                  summary={summary}
                  cells={cells()[row()] ?? []}
                  thread={threadById().get(summary.threadId)}
                  selected={summary.id === props.selectedId}
                  utc={utc()}
                  onSelect={() => props.onSelect(summary.id)}
                />
              )}
            </For>
          </Show>
        </ol>
        <div class="min-w-0 flex-1" aria-label="Exchange detail">
          <Show
            when={props.detail}
            fallback={
              <p class="p-3 text-sm text-muted">
                {props.detailError ?? (props.selectedId ? 'Loading…' : 'Select an exchange.')}
              </p>
            }
          >
            {detail => (
              <Detail
                sessionId={props.sessionId}
                loadTerminal={props.loadTerminal}
                detail={detail()}
                thread={selectedThread()}
                utc={utc()}
              />
            )}
          </Show>
        </div>
      </div>
    </div>
  );
}
