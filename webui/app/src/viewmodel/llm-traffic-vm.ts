/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM traffic page's view model (`specs/LLM-Traffic-Visualizer.md`
 * § "WebUI page").
 *
 * Pure functions over the wire model: the time order and live upsert, the
 * client-side filters, the lane gutter, the collapsible conversation
 * sections, and the URL state. The filter and the lane layout mirror the Rust
 * `ah-llm-traffic` crate and the terminal view, so the three surfaces show
 * the same thing; the body search (`q`) is the server's.
 */

import type {
  LlmTrafficAvailability,
  LlmTrafficBlock,
  LlmTrafficExchangeDetail,
  LlmTrafficExchangeSummary,
  LlmTrafficFilter,
  LlmTrafficList,
  LlmTrafficPart,
  LlmTrafficSourceKind,
  LlmTrafficState,
  LlmTrafficThread,
  LlmTrafficTunnel,
} from '@agent-harbor/rest-client';

/** The filters the page applies itself; `q` goes to the server. */
export interface TrafficPageFilter {
  q: string;
  model: string;
  thread: string;
  state: '' | LlmTrafficState;
  errors: boolean;
  /** Show non-inference traffic (the `other` thread). */
  all: boolean;
}

export const EMPTY_FILTER: TrafficPageFilter = {
  q: '',
  model: '',
  thread: '',
  state: '',
  errors: false,
  all: false,
};

/** The page's data: every exchange, the threads, and the search result. */
export interface TrafficPageData {
  list: LlmTrafficList;
  /** The server's body search, when one is active. */
  qMatches: TrafficSearchResult | null;
}

/** A body search's answer: what matched, out of what existed when it ran. */
export interface TrafficSearchResult {
  matched: Set<string>;
  /** The exchanges known when the search was issued. */
  searched: Set<string>;
}

/** Exchanges in time order: by start, then by order of appearance. */
export function sortExchanges(exchanges: LlmTrafficExchangeSummary[]): LlmTrafficExchangeSummary[] {
  return [...exchanges].sort(
    (a, b) => (a.startedAtMs ?? 0) - (b.startedAtMs ?? 0) || a.seq - b.seq,
  );
}

/** Apply a live `exchange` event: replace by id, or add. */
export function upsertExchange(
  list: LlmTrafficList,
  summary: LlmTrafficExchangeSummary,
): LlmTrafficList {
  const others = list.exchanges.filter(existing => existing.id !== summary.id);
  return { ...list, exchanges: sortExchanges([...others, summary]) };
}

function threadOf(threads: LlmTrafficThread[], summary: LlmTrafficExchangeSummary) {
  return threads.find(thread => thread.id === summary.threadId);
}

/** Whether `summary` passes the page's filters (`TrafficFilter::matches`). */
export function matchesFilter(
  summary: LlmTrafficExchangeSummary,
  threads: LlmTrafficThread[],
  filter: TrafficPageFilter,
  qMatches: TrafficSearchResult | null,
): boolean {
  const isOther = threadOf(threads, summary)?.kind === 'other';
  if (!filter.all && (!summary.inference || isOther) && filter.thread !== summary.threadId)
    return false;
  if (filter.errors && summary.state !== 'error' && summary.state !== 'incomplete') return false;
  if (filter.state && summary.state !== filter.state) return false;
  if (filter.model && summary.model !== filter.model) return false;
  if (filter.thread && summary.threadId !== filter.thread) return false;
  if (filter.q.trim()) {
    // The search covered every exchange known when it ran; one that arrived
    // after it (or before its answer) is matched on its summary.
    if (qMatches?.searched.has(summary.id)) return qMatches.matched.has(summary.id);
    const needle = filter.q.trim().toLowerCase();
    const fields = [
      summary.id,
      summary.preview,
      summary.route,
      summary.model ?? '',
      summary.account ?? '',
    ];
    const inTools = (summary.toolCalls ?? []).some(call =>
      call.name.toLowerCase().includes(needle),
    );
    if (!inTools && !fields.some(field => field.toLowerCase().includes(needle))) return false;
  }
  return true;
}

/** The exchanges the filters keep, in time order. */
export function visibleExchanges(
  data: TrafficPageData,
  filter: TrafficPageFilter,
): LlmTrafficExchangeSummary[] {
  return sortExchanges(data.list.exchanges).filter(summary =>
    matchesFilter(summary, data.list.threads, filter, data.qMatches),
  );
}

/** The distinct models, for the model select. */
export function modelsOf(exchanges: LlmTrafficExchangeSummary[]): string[] {
  return [
    ...new Set(exchanges.map(summary => summary.model).filter((m): m is string => !!m)),
  ].sort();
}

/** One cell of the lane gutter. */
export type LaneGlyph = 'dot' | 'rail' | 'fork' | 'join' | 'none';

export interface LaneCell {
  lane: number;
  glyph: LaneGlyph;
}

/**
 * The lane gutter of each visible row (mirrors the terminal view's
 * `lane_cells`): a dot on the row's own lane, a rail where a thread is active
 * between its fork and its join, a fork and a join connector at those rows.
 * Lanes are compacted to the ones the visible rows use.
 */
export function laneCells(
  visible: LlmTrafficExchangeSummary[],
  threads: LlmTrafficThread[],
): LaneCell[][] {
  const rowOf = new Map(visible.map((summary, row) => [summary.id, row]));
  const spans: {
    lane: number;
    start: number;
    end: number;
    fork: number | undefined;
    join: number | undefined;
    id: string;
  }[] = [];
  for (const thread of threads) {
    const rows = visible.flatMap((summary, row) => (summary.threadId === thread.id ? [row] : []));
    if (rows.length === 0) continue;
    const first = rows[0]!;
    const last = rows[rows.length - 1]!;
    const forkRow = thread.forkFrom !== undefined ? rowOf.get(thread.forkFrom) : undefined;
    const joinRow = thread.joinAt !== undefined ? rowOf.get(thread.joinAt) : undefined;
    const fork = forkRow !== undefined && forkRow <= first ? forkRow : undefined;
    const join = joinRow !== undefined && joinRow >= last ? joinRow : undefined;
    const isMain = thread.kind === 'main';
    spans.push({
      lane: thread.lane,
      start: isMain ? 0 : (fork ?? first),
      end: isMain ? visible.length - 1 : (join ?? last),
      fork,
      join,
      id: thread.id,
    });
  }
  const lanes = [...new Set(spans.map(span => span.lane))].sort((a, b) => a - b);
  return visible.map((summary, row) =>
    lanes.map(lane => {
      let glyph: LaneGlyph = 'none';
      for (const span of spans) {
        if (span.lane !== lane || row < span.start || row > span.end) continue;
        const candidate: LaneGlyph =
          summary.threadId === span.id
            ? 'dot'
            : row === span.fork
              ? 'fork'
              : row === span.join
                ? 'join'
                : 'rail';
        if (glyph === 'none' || candidate === 'dot') glyph = candidate;
      }
      return { lane, glyph };
    }),
  );
}

/** One collapsible section of the conversation tab. */
export interface ConversationSection {
  key: string;
  title: string;
  /** `role` of the message, `system`, `tools`, `response`, … */
  role: string;
  kind: LlmTrafficBlock['kind'] | 'system' | 'tools' | 'earlier' | 'note';
  body: string;
  collapsedByDefault: boolean;
}

function prettyJson(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

function blockTitle(role: string, block: LlmTrafficBlock): string {
  switch (block.kind) {
    case 'text':
      return `${role} · text`;
    case 'thinking':
      return `${role} · thinking`;
    case 'tool_use':
      return `${role} · tool call ${block.toolName ?? '?'}`;
    case 'tool_result':
      return `${role} · tool result${block.isError ? ' (error)' : ''}`;
    case 'image':
      return `${role} · image`;
    default:
      return `${role} · other`;
  }
}

function blockBody(block: LlmTrafficBlock): string {
  const id = block.toolId ? `[${block.toolId}]\n` : '';
  switch (block.kind) {
    case 'tool_use':
      return id + prettyJson(block.input ?? '');
    case 'tool_result':
      return id + (block.text ?? '');
    case 'other':
      return prettyJson(block.raw ?? '');
    default:
      return block.text ?? '';
  }
}

/**
 * The conversation tab's sections (mirrors the terminal view): system prompt
 * and tool definitions collapsed, messages before the last two behind one
 * "N earlier messages" section, every block collapsible.
 */
export function conversationSections(detail: LlmTrafficExchangeDetail): ConversationSection[] {
  const sections: ConversationSection[] = [];
  const conversation = detail.conversation;
  if (!conversation) {
    sections.push({
      key: 'none',
      title:
        detail.summary.bodies === 'absent'
          ? 'No bodies: traffic capture was off for this session'
          : 'The request has no parsable body',
      role: 'note',
      kind: 'note',
      body: '',
      collapsedByDefault: false,
    });
    return sections;
  }
  if (conversation.parseError) {
    sections.push({
      key: 'parse',
      title: `Request not parsed: ${conversation.parseError} (see the Request tab)`,
      role: 'note',
      kind: 'note',
      body: '',
      collapsedByDefault: false,
    });
  }
  if (conversation.system.length > 0) {
    const text = conversation.system.map(block => block.text ?? '').join('\n\n');
    sections.push({
      key: 'system',
      title: `System prompt (${text.length} chars)`,
      role: 'system',
      kind: 'system',
      body: text,
      collapsedByDefault: true,
    });
  }
  if (conversation.tools.length > 0) {
    sections.push({
      key: 'tools',
      title: `Tools (${conversation.tools.length})`,
      role: 'tools',
      kind: 'tools',
      body: conversation.tools
        .map(tool =>
          tool.description ? `${tool.name} — ${tool.description.split('\n')[0]}` : tool.name,
        )
        .join('\n'),
      collapsedByDefault: true,
    });
  }
  const earlier = Math.max(0, conversation.messages.length - 2);
  if (earlier > 0) {
    sections.push({
      key: 'earlier',
      title: `${earlier} earlier messages`,
      role: 'earlier',
      kind: 'earlier',
      body: conversation.messages
        .slice(0, earlier)
        .flatMap(message =>
          message.blocks.map(
            block => `${blockTitle(message.role, block)}: ${blockBody(block).split('\n')[0]}`,
          ),
        )
        .join('\n'),
      collapsedByDefault: true,
    });
  }
  conversation.messages.slice(earlier).forEach((message, offset) => {
    message.blocks.forEach((block, index) => {
      sections.push({
        key: `m${earlier + offset}b${index}`,
        title: blockTitle(message.role, block),
        role: message.role,
        kind: block.kind,
        body: blockBody(block),
        collapsedByDefault: false,
      });
    });
  });
  const response = detail.responseContent;
  if (response) {
    response.blocks.forEach((block, index) => {
      sections.push({
        key: `r${index}`,
        title: blockTitle('assistant', block),
        role: 'response',
        kind: block.kind,
        body: blockBody(block),
        collapsedByDefault: false,
      });
    });
  }
  return sections;
}

/** The facts line of a parsed response. */
export function responseFacts(detail: LlmTrafficExchangeDetail): string[] {
  const response = detail.responseContent;
  if (!response) return [];
  const facts: string[] = [];
  if (response.stopReason) facts.push(`stop: ${response.stopReason}`);
  if (response.error) facts.push(`error: ${response.error}`);
  if (response.parseError) facts.push(`not parsed: ${response.parseError}`);
  if (response.eventCount > 0) facts.push(`${response.eventCount} stream events`);
  return facts;
}

/** A part's body, pretty-printed when it is JSON. */
export function partBody(part: LlmTrafficPart | undefined): string {
  return part ? prettyJson(part.body) : '';
}

/** `HH:MM:SS.mmm` in the viewer's time zone (UTC when `utc`). */
export function formatClock(ms: number | undefined, utc = false): string {
  if (ms === undefined) return '--:--:--.---';
  const date = new Date(ms);
  const pad = (value: number, width = 2) => String(value).padStart(width, '0');
  const [h, m, s, milli] = utc
    ? [date.getUTCHours(), date.getUTCMinutes(), date.getUTCSeconds(), date.getUTCMilliseconds()]
    : [date.getHours(), date.getMinutes(), date.getSeconds(), date.getMilliseconds()];
  return `${pad(h)}:${pad(m)}:${pad(s)}.${pad(milli, 3)}`;
}

/** A duration for the list. */
export function formatDuration(ms: number | undefined): string {
  if (ms === undefined) return '–';
  return ms < 10_000 ? `${ms} ms` : `${(ms / 1000).toFixed(1)} s`;
}

/** A token count for the list. */
export function formatTokens(value: number | undefined): string {
  if (value === undefined) return '–';
  return value >= 10_000 ? `${Math.round(value / 1000)}k` : String(value);
}

/** The status cell: the HTTP status, and the state when it is not complete. */
export function stateLabel(summary: LlmTrafficExchangeSummary): string {
  if (summary.state === 'complete')
    return summary.status !== undefined ? String(summary.status) : 'ok';
  return summary.status !== undefined ? `${summary.status} ${summary.state}` : summary.state;
}

/** The task page at the exchange's moment (`/tasks/{id}?at=<ms>`). */
export function timelineHref(
  sessionId: string,
  summary: LlmTrafficExchangeSummary,
): string | undefined {
  if (summary.startedAtMs === undefined) return undefined;
  return `/tasks/${encodeURIComponent(sessionId)}?at=${summary.startedAtMs}`;
}

/** The URL query the page keeps its state in. */
export interface TrafficUrlState {
  filter: TrafficPageFilter;
  selected: string | undefined;
}

type Params = Partial<Record<string, string | string[] | undefined>>;

function param(params: Params, key: string): string {
  const value = params[key];
  return typeof value === 'string' ? value : Array.isArray(value) ? (value[0] ?? '') : '';
}

const STATES: LlmTrafficState[] = ['complete', 'incomplete', 'error', 'partial'];

/** Read the page's state from its URL query. */
export function readUrlState(params: Params): TrafficUrlState {
  const state = param(params, 'state');
  return {
    filter: {
      q: param(params, 'q'),
      model: param(params, 'model'),
      thread: param(params, 'thread'),
      state: (STATES as string[]).includes(state) ? (state as LlmTrafficState) : '',
      errors: param(params, 'errors') === '1',
      all: param(params, 'all') === '1',
    },
    selected: param(params, 'x') || undefined,
  };
}

/** The query values for the page's state (`undefined` removes a key). */
export function writeUrlState(state: TrafficUrlState): Record<string, string | undefined> {
  const { filter } = state;
  return {
    q: filter.q || undefined,
    model: filter.model || undefined,
    thread: filter.thread || undefined,
    state: filter.state || undefined,
    errors: filter.errors ? '1' : undefined,
    all: filter.all ? '1' : undefined,
    x: state.selected,
  };
}

/** The server filter for a body search. */
export function serverSearchFilter(q: string): LlmTrafficFilter {
  return { q, inference: false };
}

/**
 * Whether a live update changed what the detail shows: new content or a new
 * state. The stream sends one update per stored chunk, most of which leave
 * the summary as it was.
 */
export function exchangeChanged(
  previous: LlmTrafficExchangeSummary | undefined,
  next: LlmTrafficExchangeSummary,
): boolean {
  return (
    previous === undefined ||
    previous.state !== next.state ||
    previous.requestBytes !== next.requestBytes ||
    previous.responseBytes !== next.responseBytes ||
    previous.endedAtMs !== next.endedAtMs ||
    previous.bodies !== next.bodies
  );
}

// ---------------------------------------------------------------------------
// Traffic sources (`specs/LLM-Traffic-Sources.md`)
// ---------------------------------------------------------------------------

/** Where the task page's availability check stands. */
export type TrafficAvailabilityCheck =
  | { status: 'loading' }
  | { status: 'failed' }
  | { status: 'ready'; availability: LlmTrafficAvailability };

/** How the task page draws its "LLM traffic" button. */
export interface TrafficButtonState {
  disabled: boolean;
  /** The explanation shown on hover, focus and click; empty when enabled. */
  tooltip: string;
}

/**
 * LTS-AREQ2: the button is disabled only when the server established there
 * is no traffic (`none`). A check in flight, or one that failed, leaves it
 * enabled, so a failed check never hides traffic.
 */
export function trafficButtonState(check: TrafficAvailabilityCheck): TrafficButtonState {
  if (check.status === 'ready' && check.availability.state === 'none') {
    return { disabled: true, tooltip: check.availability.detail };
  }
  return { disabled: false, tooltip: '' };
}

/** How the traffic page words an empty exchange list. */
export interface TrafficEmptyState {
  /** True only for `none`: the one state that may say "no traffic". */
  noTraffic: boolean;
  message: string;
  /** Each source that was not read, with its state and reason. */
  sources: string[];
}

const SOURCE_LABELS: Record<LlmTrafficSourceKind, string> = {
  'session-events': "session's own capture",
  'proxy-capture': "remote LLM proxy's capture log",
  'relay-tunnels': "device relay's tunnel log",
};

/**
 * LTS-AREQ1: the empty list's wording. Without an availability report (an
 * older server) nothing is established, so the page says what it read
 * rather than that there is nothing.
 */
export function trafficEmptyState(
  availability: LlmTrafficAvailability | undefined,
): TrafficEmptyState {
  if (!availability) {
    return {
      noTraffic: false,
      message:
        'Nothing in the records this server holds. It does not report where else this ' +
        "session's traffic could be, so that cannot be ruled out.",
      sources: [],
    };
  }
  const sources = availability.sources
    .filter(source => source.state === 'unreachable' || source.state === 'pending')
    .map(
      source =>
        `${SOURCE_LABELS[source.kind]}: ${source.state}${source.reason ? ` (${source.reason})` : ''}`,
    );
  return { noTraffic: availability.state === 'none', message: availability.detail, sources };
}

/** The "Connections" panel: the device relay's tunnels (LTS-AREQ4). */
export interface TunnelPanel {
  opened: number;
  refused: number;
  /** Refused tunnels first (they explain missing traffic), then in time order. */
  rows: LlmTrafficTunnel[];
}

export function tunnelPanel(tunnels: LlmTrafficTunnel[] | undefined): TunnelPanel | null {
  if (!tunnels || tunnels.length === 0) return null;
  const refused = tunnels.filter(tunnel => tunnel.refused).length;
  const rows = [...tunnels].sort(
    (a, b) => Number(b.refused) - Number(a.refused) || (a.atMs ?? 0) - (b.atMs ?? 0),
  );
  return { opened: tunnels.length - refused, refused, rows };
}
