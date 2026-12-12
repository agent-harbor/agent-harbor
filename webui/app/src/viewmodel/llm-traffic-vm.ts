/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM traffic view's wire-level functions (`specs/LLM-Traffic-Visualizer.md`
 * § "WebUI page" and § "WebUI redesign: the LLM view").
 *
 * Pure functions over the wire model: the time order and live upsert, the
 * lane gutter, the URL state and the availability wording. The lane layout
 * mirrors the Rust `ah-llm-traffic` crate and the terminal view; the list's
 * columns, filters and totals are in `llm-traffic-table.ts`, the detail's
 * turn, diff and events in `llm-traffic-turn.ts`; the body search is the
 * server's.
 */

import type {
  LlmTrafficAvailability,
  LlmTrafficExchangeSummary,
  LlmTrafficFilter,
  LlmTrafficList,
  LlmTrafficSourceKind,
  LlmTrafficThread,
  LlmTrafficTunnel,
} from '@agent-harbor/rest-client';
import { format, t, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';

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

/**
 * The status cell: the HTTP status, and the state when it is not complete.
 * The state (`error`, `incomplete`, …) is the wire's, shown as the filter
 * box spells it.
 */
export function stateLabel(summary: LlmTrafficExchangeSummary): string {
  if (summary.state === 'complete')
    return summary.status !== undefined
      ? String(summary.status)
      : format(
          t({ comment: 'Status cell of an LLM call that completed without an HTTP status' })`ok`,
        );
  return summary.status !== undefined ? `${summary.status} ${summary.state}` : summary.state;
}

/** The URL query the view keeps its state in: the filter box's text and the exchange. */
export interface TrafficUrlState {
  /** The filter box's text (`?q=`). */
  query: string;
  selected: string | undefined;
}

type Params = Partial<Record<string, string | string[] | undefined>>;

function param(params: Params, key: string): string {
  const value = params[key];
  return typeof value === 'string' ? value : Array.isArray(value) ? (value[0] ?? '') : '';
}

/**
 * Read the view's state from its URL query (`?q=…&x=…`). A link from before
 * the filter box (`?errors=1&all=1&model=…&thread=…&state=…`) reads as the
 * same query.
 */
export function readUrlState(params: Params): TrafficUrlState {
  const terms: string[] = [];
  if (param(params, 'model')) terms.push(`model:${param(params, 'model')}`);
  if (param(params, 'thread')) terms.push(`thread:${param(params, 'thread')}`);
  if (param(params, 'state')) terms.push(`state:${param(params, 'state')}`);
  if (param(params, 'errors') === '1') terms.push('state:error,incomplete');
  if (param(params, 'all') === '1') terms.push('kind:inference,other');
  const q = param(params, 'q');
  return {
    query: [q, ...terms].filter(Boolean).join(' '),
    selected: param(params, 'x') || undefined,
  };
}

/** The query values for the view's state (`undefined` removes a key, the legacy ones included). */
export function writeUrlState(state: TrafficUrlState): Record<string, string | undefined> {
  return {
    q: state.query.trim() || undefined,
    x: state.selected,
    model: undefined,
    thread: undefined,
    state: undefined,
    errors: undefined,
    all: undefined,
  };
}

/** The server filter for a body search (`body:` terms). */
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

const SOURCE_LABELS: Record<LlmTrafficSourceKind, Msg> = {
  'session-events': t`session's own capture`,
  'proxy-capture': t`remote LLM proxy's capture log`,
  'relay-tunnels': t`device relay's tunnel log`,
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
      message: format(
        t`Nothing in the records this server holds. It does not report where else this session's traffic could be, so that cannot be ruled out.`,
      ),
      sources: [],
    };
  }
  const sources = availability.sources
    .filter(source => source.state === 'unreachable' || source.state === 'pending')
    .map(source => {
      // The state and the reason are the server's codes, shown as sent.
      const label = format(SOURCE_LABELS[source.kind] ?? verbatim(source.kind));
      const state = source.state;
      const reason = source.reason;
      return reason
        ? format(
            t({
              comment:
                'A traffic source that was not read: its name, its state code (unreachable, pending) and the reason code',
            })`${label}: ${state} (${reason})`,
          )
        : format(
            t({
              comment:
                'A traffic source that was not read: its name and its state code (unreachable, pending)',
            })`${label}: ${state}`,
          );
    });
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
