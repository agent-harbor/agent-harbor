/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM view's list (specs/LLM-Traffic-Visualizer.md § "WebUI redesign:
 * the LLM view", LTV-AREQ2 and LTV-AREQ3): the prompt-token arithmetic,
 * the columns and the order they drop in, sorting, the totals of the visible
 * rows, the per-row badges and related rows, and the filter box's language
 * (the sidebars' `filter-language.ts` over the traffic's keys). Pure.
 */

import {
  canonicalFilterQuery,
  compareNumeric,
  parseFilterQuery,
  type FilterClause,
  type FilterLanguageSpec,
  type ParsedFilterQuery,
} from '@agent-harbor/webui-shared/lib/filter-language';
import type {
  Candidate,
  FilterCompletionLanguage,
} from '@agent-harbor/webui-shared/lib/history-completion';
import { modelLabel } from '@agent-harbor/webui-shared/lib/model-display-name';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { formatDecimal } from '~/lib/voice/number-format';

import type {
  LlmTrafficExchangeSummary,
  LlmTrafficThread,
  LlmTrafficUsage,
} from '@agent-harbor/rest-client';

import type { TrafficSearchResult } from './llm-traffic-vm';

// ---------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------

/** The prompt's tokens: the whole prompt, the part read from the cache, the part written to it. */
export interface PromptTokens {
  total: number;
  cached: number;
  written: number;
}

/**
 * The prompt an exchange sent, in tokens. Anthropic reports its input
 * without the cached part (`input + cacheRead + cacheWrite` is the prompt);
 * the OpenAI and Gemini APIs report the whole prompt as their input, the
 * cached part included. `undefined` without usage.
 */
export function promptTokens(
  usage: LlmTrafficUsage | undefined,
  api?: LlmTrafficExchangeSummary['api'],
): PromptTokens | undefined {
  if (!usage || usage.inputTokens === undefined) return undefined;
  const cached = usage.cacheReadTokens ?? 0;
  const written = usage.cacheWriteTokens ?? 0;
  const exclusive = api === 'anthropic-messages' || usage.cacheWriteTokens !== undefined;
  const total = exclusive ? usage.inputTokens + cached + written : usage.inputTokens;
  return { total, cached, written };
}

/** The share of the prompt read from the cache, 0–1. */
export function cachedShare(tokens: PromptTokens | undefined): number {
  return tokens && tokens.total > 0 ? Math.min(1, tokens.cached / tokens.total) : 0;
}

/** `92.1k`, `640`, `1.21M`. */
export function compactNumber(value: number | undefined): string {
  if (value === undefined) return '–';
  // Decimals in the interface locale; the k and M suffixes are messages, so
  // a translation can use its own abbreviations.
  if (value >= 1e6) {
    const millions = formatDecimal(value / 1e6, value >= 1e7 ? 1 : 2);
    return format(t({ comment: 'millions, abbreviated: 1.21M' })`${millions}M`);
  }
  if (value >= 1e3) {
    const thousands = formatDecimal(value / 1e3, 1);
    return format(t({ comment: 'thousands, abbreviated: 92.1k' })`${thousands}k`);
  }
  return String(Math.round(value));
}

/** `$0.014`, `$1.20`; `–` when unpriced. */
export function formatCost(usd: number | undefined): string {
  if (usd === undefined) return '–';
  if (usd === 0) return '$0';
  if (usd < 0.001) {
    const least = formatDecimal(0.001, 3);
    return format(t({ comment: 'an amount in US dollars below the least shown' })`<$${least}`);
  }
  const amount = formatDecimal(usd, usd < 1 ? 3 : 2);
  return format(t({ comment: 'an amount in US dollars: $1.20' })`$${amount}`);
}

/** The WebUI's one byte format (`812 B`, `~88 KB`, `~12 MB`; webui-shared lib/pipe-bytes.ts). */
export { formatBytes } from '@agent-harbor/webui-shared/lib/pipe-bytes';

/** `0.3s`, `2.1s`, `1m12s`. */
export function formatSeconds(ms: number | undefined): string {
  if (ms === undefined) return '–';
  if (ms < 60_000) {
    const secs = formatDecimal(ms / 1000, ms < 10_000 ? 1 : 0);
    return format(t({ comment: 'a duration in seconds, abbreviated: 2.1s' })`${secs}s`);
  }
  const minutes = Math.floor(ms / 60_000);
  const seconds = String(Math.round((ms % 60_000) / 1000)).padStart(2, '0');
  return format(
    t({ comment: 'a duration in minutes and seconds, abbreviated: 1m12s' })`${minutes}m${seconds}s`,
  );
}

/** `+41.2s`, `+3m05s`, relative to the session's first exchange. */
export function relativeTime(ms: number | undefined, origin: number | undefined): string {
  if (ms === undefined || origin === undefined) return '–';
  const delta = Math.max(0, ms - origin);
  if (delta < 60_000) {
    const secs = formatDecimal(delta / 1000, 1);
    return format(t({ comment: 'time since the first exchange, abbreviated: +41.2s' })`+${secs}s`);
  }
  if (delta < 3_600_000) {
    const minutes = Math.floor(delta / 60_000);
    const seconds = String(Math.floor((delta % 60_000) / 1000)).padStart(2, '0');
    return format(
      t({ comment: 'time since the first exchange, abbreviated: +3m05s' })`+${minutes}m${seconds}s`,
    );
  }
  const hours = Math.floor(delta / 3_600_000);
  const minutes = String(Math.floor((delta % 3_600_000) / 60_000)).padStart(2, '0');
  return format(
    t({ comment: 'time since the first exchange, abbreviated: +1h05m' })`+${hours}h${minutes}m`,
  );
}

/** The time before the first byte of the response. */
export function waitMs(summary: LlmTrafficExchangeSummary): number | undefined {
  if (summary.startedAtMs === undefined || summary.respondedAtMs === undefined) return undefined;
  return Math.max(0, summary.respondedAtMs - summary.startedAtMs);
}

// ---------------------------------------------------------------------------
// Rows: the thread's previous exchange, Δ, badges, related rows
// ---------------------------------------------------------------------------

/** One row of the list, with what is derived from its neighbours. */
export interface TrafficRow {
  summary: LlmTrafficExchangeSummary;
  thread: LlmTrafficThread | undefined;
  prompt: PromptTokens | undefined;
  /** The prompt's growth since the previous exchange of the thread; undefined for its first. */
  growth: number | undefined;
  /** The previous exchange of the same thread. */
  previousId: string | undefined;
  /** The next exchange of the same thread. */
  nextId: string | undefined;
  badges: TrafficBadge[];
}

export type TrafficBadge = 'slow-first-byte' | 'max-tokens' | 'cache-miss' | 'retried';

// The labels and titles are getters, formatted when read, so they follow the
// current locale. `max_tokens` is the API's stop reason, shown as is.
export const BADGE_LABELS: Record<TrafficBadge, { glyph: string; label: string; title: string }> = {
  'slow-first-byte': {
    glyph: '◔',
    get label() {
      return format(t({ comment: 'Badge: the response was slow to start' })`slow`);
    },
    get title() {
      return format(t`Slow first byte (over 5 s waiting)`);
    },
  },
  'max-tokens': {
    glyph: '⤒',
    label: 'max_tokens',
    get title() {
      return format(t`Stopped at the max_tokens limit`);
    },
  },
  'cache-miss': {
    glyph: '○',
    get label() {
      return format(t({ comment: 'Badge: the prompt cache was not hit' })`cache miss`);
    },
    get title() {
      return format(t`Cache miss: most of the prompt was not cached`);
    },
  },
  retried: {
    glyph: '↻',
    get label() {
      return format(t({ comment: 'Badge: this call retries a failed one' })`retried`);
    },
    get title() {
      return format(t`A retry of the previous call, which failed`);
    },
  },
};

/** A first byte later than this is slow. */
export const SLOW_FIRST_BYTE_MS = 5000;

const isFailure = (summary: LlmTrafficExchangeSummary | undefined) =>
  summary !== undefined && (summary.state === 'error' || summary.state === 'incomplete');

/**
 * The rows of the exchanges (in time order), each with its thread's
 * previous and next exchange, its prompt growth and its badges.
 */
export function trafficRows(
  exchanges: readonly LlmTrafficExchangeSummary[],
  threads: readonly LlmTrafficThread[],
): TrafficRow[] {
  const threadById = new Map(threads.map(thread => [thread.id, thread]));
  const lastOfThread = new Map<string, number>();
  const ordered = [...exchanges].sort(
    (a, b) => (a.startedAtMs ?? 0) - (b.startedAtMs ?? 0) || a.seq - b.seq,
  );
  const rows: TrafficRow[] = ordered.map(summary => ({
    summary,
    thread: threadById.get(summary.threadId),
    prompt: promptTokens(summary.usage, summary.api),
    growth: undefined,
    previousId: undefined,
    nextId: undefined,
    badges: [],
  }));
  rows.forEach((row, index) => {
    const before = lastOfThread.get(row.summary.threadId);
    lastOfThread.set(row.summary.threadId, index);
    const previous = before !== undefined ? rows[before] : undefined;
    if (previous) {
      row.previousId = previous.summary.id;
      previous.nextId = row.summary.id;
      if (row.prompt && previous.prompt) row.growth = row.prompt.total - previous.prompt.total;
    }
    const wait = waitMs(row.summary);
    if (wait !== undefined && wait > SLOW_FIRST_BYTE_MS) row.badges.push('slow-first-byte');
    const stop = row.summary.stopReason?.toLowerCase();
    if (stop === 'max_tokens' || stop === 'length' || stop === 'max_output_tokens')
      row.badges.push('max-tokens');
    if (
      previous &&
      row.thread?.kind === 'main' &&
      row.prompt &&
      row.prompt.total >= 2000 &&
      cachedShare(row.prompt) < 0.5
    )
      row.badges.push('cache-miss');
    if (
      previous &&
      isFailure(previous.summary) &&
      previous.summary.messageCount === row.summary.messageCount
    )
      row.badges.push('retried');
  });
  return rows;
}

/**
 * The rows related to the selected one (LTV-AREQ2): the exchange that carries
 * its tool results (the next of its thread, when it called tools) and the one
 * whose tools it answers (the previous of its thread, when it carries results).
 */
export function relatedRows(rows: readonly TrafficRow[], selectedId: string | undefined) {
  const out = new Map<string, 'results' | 'calls'>();
  const row = rows.find(candidate => candidate.summary.id === selectedId);
  if (!row) return out;
  if ((row.summary.toolCalls ?? []).length > 0 && row.nextId) out.set(row.nextId, 'results');
  const previous = rows.find(candidate => candidate.summary.id === row.previousId);
  if (row.summary.toolResults > 0 && previous && (previous.summary.toolCalls ?? []).length > 0)
    out.set(previous.summary.id, 'calls');
  return out;
}

// ---------------------------------------------------------------------------
// Columns, sorting, totals
// ---------------------------------------------------------------------------

export type TrafficColumn =
  | 'lane'
  | 'seq'
  | 'time'
  | 'thread'
  | 'model'
  | 'status'
  | 'prompt'
  | 'delta'
  | 'out'
  | 'cost'
  | 'dur'
  | 'summary';

/** A column: its header, its width (px; the summary takes the rest), its priority (1 drops last). */
export interface TrafficColumnSpec {
  id: TrafficColumn;
  label: string;
  title: string;
  width: number;
  priority: number;
  align: 'left' | 'right';
  sortable: boolean;
}

/**
 * LTV-AREQ2's columns, in display order, with their priorities. The labels
 * and titles are getters, formatted when read; `#`, `Δ` and the lane gutter's
 * empty label are symbols, not words.
 */
export const TRAFFIC_COLUMNS: readonly TrafficColumnSpec[] = [
  {
    id: 'lane',
    label: '',
    get title() {
      return format(t`Thread lanes`);
    },
    width: 0,
    priority: 1,
    align: 'left',
    sortable: false,
  },
  {
    id: 'seq',
    label: '#',
    get title() {
      return format(t`Exchange number`);
    },
    width: 22,
    priority: 2,
    align: 'right',
    sortable: true,
  },
  {
    id: 'time',
    get label() {
      return format(t({ comment: 'Column header of the LLM traffic list' })`time`);
    },
    get title() {
      return format(t`Since the first exchange (click: absolute)`);
    },
    width: 46,
    priority: 3,
    align: 'right',
    sortable: true,
  },
  {
    id: 'thread',
    get label() {
      return format(t({ comment: 'Column header of the LLM traffic list' })`thread`);
    },
    get title() {
      return format(t`Thread, when it changes or is not main`);
    },
    width: 46,
    priority: 4,
    align: 'left',
    sortable: true,
  },
  {
    id: 'model',
    get label() {
      return format(t({ comment: 'Column header of the LLM traffic list' })`model`);
    },
    get title() {
      return format(t`Model`);
    },
    width: 90,
    priority: 5,
    align: 'left',
    sortable: true,
  },
  {
    id: 'status',
    get label() {
      return format(
        t({ comment: 'Column header of the LLM traffic list: abbreviation of status' })`st`,
      );
    },
    get title() {
      return format(t`HTTP status or state`);
    },
    // The state glyph (◐, ⚠) and three digits, whole (VIEW-23).
    width: 40,
    priority: 6,
    align: 'right',
    sortable: true,
  },
  {
    id: 'prompt',
    get label() {
      return format(t({ comment: 'Column header of the LLM traffic list: prompt tokens' })`prompt`);
    },
    get title() {
      return format(t`Prompt tokens; the bar: cache read, cache write, uncached`);
    },
    width: 70,
    priority: 7,
    align: 'right',
    sortable: true,
  },
  {
    id: 'delta',
    label: 'Δ',
    get title() {
      return format(t`Prompt growth since the previous exchange of the thread (computed)`);
    },
    width: 40,
    priority: 8,
    align: 'right',
    sortable: true,
  },
  {
    id: 'out',
    get label() {
      return format(t({ comment: 'Column header of the LLM traffic list: output tokens' })`out`);
    },
    get title() {
      return format(t`Output tokens`);
    },
    width: 36,
    priority: 9,
    align: 'right',
    sortable: true,
  },
  {
    id: 'cost',
    get label() {
      return format(t({ comment: 'Column header of the LLM traffic list' })`cost`);
    },
    get title() {
      return format(t`API-equivalent cost (computed)`);
    },
    width: 42,
    priority: 10,
    align: 'right',
    sortable: true,
  },
  {
    id: 'dur',
    get label() {
      return format(
        t({ comment: 'Column header of the LLM traffic list: abbreviation of duration' })`dur`,
      );
    },
    get title() {
      return format(t`Duration; the dark part is the wait for the first byte`);
    },
    width: 64,
    priority: 11,
    align: 'left',
    sortable: true,
  },
  {
    id: 'summary',
    get label() {
      return format(t({ comment: 'Column header of the LLM traffic list' })`summary`);
    },
    get title() {
      return format(t`Tools called, then the preview`);
    },
    width: 80,
    priority: 12,
    align: 'left',
    sortable: false,
  },
];

/** The space between two cells (Tailwind `gap-1.5`), and the row's side padding. */
export const COLUMN_GAP = 6;

/** The lane gutter's width for `lanes` lanes. */
export const laneGutterWidth = (lanes: number) => Math.max(1, lanes) * 10 + 4;

/**
 * The columns shown at `width` px: the chosen ones, highest priority first,
 * while they fit (the summary needs its minimum); the lane gutter, `#`, time,
 * model and status are never dropped, so the scanning columns stay.
 */
export function visibleColumns(
  width: number,
  lanes: number,
  hidden: ReadonlySet<TrafficColumn> = new Set(),
): TrafficColumn[] {
  const kept = new Set<TrafficColumn>();
  let used = 8;
  const byPriority = [...TRAFFIC_COLUMNS].sort((a, b) => a.priority - b.priority);
  for (const column of byPriority) {
    if (hidden.has(column.id) && column.id !== 'lane') continue;
    const w = column.id === 'lane' ? laneGutterWidth(lanes) : column.width;
    const essential = column.priority <= 6;
    if (!essential && used + w + COLUMN_GAP > width) continue;
    kept.add(column.id);
    used += w + COLUMN_GAP;
  }
  return TRAFFIC_COLUMNS.map(column => column.id).filter(id => kept.has(id));
}

export type SortDirection = 'asc' | 'desc';
export interface TrafficSort {
  column: TrafficColumn;
  direction: SortDirection;
}

/** The default order: time, oldest first. */
export const DEFAULT_SORT: TrafficSort = { column: 'time', direction: 'asc' };

function sortKey(row: TrafficRow, column: TrafficColumn): number | string {
  const summary = row.summary;
  switch (column) {
    case 'seq':
      return summary.seq;
    case 'time':
      return summary.startedAtMs ?? 0;
    case 'thread':
      return row.thread?.label ?? '';
    case 'model':
      return modelLabel(summary.model);
    case 'status':
      return summary.status ?? (summary.state === 'complete' ? 0 : 1000);
    case 'prompt':
      return row.prompt?.total ?? -1;
    case 'delta':
      return row.growth ?? -Infinity;
    case 'out':
      return summary.usage?.outputTokens ?? -1;
    case 'cost':
      return summary.costUsd ?? -1;
    case 'dur':
      return summary.durationMs ?? -1;
    default:
      return summary.seq;
  }
}

/** The rows in the sort's order (stable: ties keep time order). */
export function sortRows(rows: readonly TrafficRow[], sort: TrafficSort): TrafficRow[] {
  if (sort.column === 'time' && sort.direction === 'asc') return [...rows];
  const sign = sort.direction === 'asc' ? 1 : -1;
  return rows
    .map((row, index) => ({ row, index }))
    .sort((a, b) => {
      const ka = sortKey(a.row, sort.column);
      const kb = sortKey(b.row, sort.column);
      const order =
        typeof ka === 'string' || typeof kb === 'string'
          ? String(ka).localeCompare(String(kb))
          : ka - kb;
      return order * sign || a.index - b.index;
    })
    .map(item => item.row);
}

/** Clicking a header: that column, flipping the direction when it was already the sort. */
export function nextSort(current: TrafficSort, column: TrafficColumn): TrafficSort {
  if (current.column === column)
    return { column, direction: current.direction === 'asc' ? 'desc' : 'asc' };
  // Numbers read biggest first; names and time, in order.
  const ascending =
    column === 'time' || column === 'seq' || column === 'thread' || column === 'model';
  return { column, direction: ascending ? 'asc' : 'desc' };
}

/** The footer's totals over the visible rows (a filter is also an aggregation). */
export interface TrafficTotals {
  shown: number;
  of: number;
  prompt: number;
  cached: number;
  /** Prompt tokens written to the provider's cache. */
  written: number;
  out: number;
  cost: number;
  /** What the priced exchanges would have cost without the prompt cache, less their cost. */
  saved: number;
  /** Whether any shown exchange has no price. */
  unpriced: boolean;
  /** Time spent in calls (the union of the shown exchanges' intervals). */
  callMs: number;
}

export function visibleTotals(rows: readonly TrafficRow[], of: number): TrafficTotals {
  let prompt = 0;
  let cached = 0;
  let written = 0;
  let saved = 0;
  let out = 0;
  let cost = 0;
  let unpriced = false;
  const spans: [number, number][] = [];
  for (const row of rows) {
    prompt += row.prompt?.total ?? 0;
    cached += row.prompt?.cached ?? 0;
    written += row.prompt?.written ?? 0;
    if (row.summary.costBreakdown && row.summary.costUsd !== undefined)
      saved += row.summary.costBreakdown.withoutCacheUsd - row.summary.costUsd;
    out += row.summary.usage?.outputTokens ?? 0;
    if (row.summary.costUsd !== undefined) cost += row.summary.costUsd;
    else if (row.summary.inference && (row.prompt || row.summary.usage?.outputTokens))
      unpriced = true;
    const { startedAtMs, endedAtMs } = row.summary;
    if (startedAtMs !== undefined && endedAtMs !== undefined) spans.push([startedAtMs, endedAtMs]);
  }
  // Overlapping calls (a sub-agent beside the main thread) count once.
  spans.sort((a, b) => a[0] - b[0]);
  let callMs = 0;
  let end = -Infinity;
  for (const [s, e] of spans) {
    if (s > end) {
      callMs += e - s;
      end = e;
    } else if (e > end) {
      callMs += e - end;
      end = e;
    }
  }
  return { shown: rows.length, of, prompt, cached, written, out, cost, saved, unpriced, callMs };
}

/** The footer's line: `23 of 41 · 1.21M prompt (87% cached) · 18.4k out · $0.41 · 3m12s in calls`. */
export function totalsLine(totals: TrafficTotals): string {
  const { shown, of } = totals;
  const parts = [
    format(t({ comment: 'Footer: rows shown of all rows, e.g. "23 of 41"' })`${shown} of ${of}`),
  ];
  if (totals.prompt > 0) {
    const share = Math.round((totals.cached / totals.prompt) * 100);
    const prompt = compactNumber(totals.prompt);
    if (totals.saved >= 0.0005) {
      const saved = formatCost(totals.saved);
      parts.push(
        format(
          t({
            comment:
              'Footer: prompt tokens (e.g. 1.21M), the percentage read from the cache, and what the cache saved (e.g. $0.12)',
          })`${prompt} prompt (${share}% cached, saved ${saved})`,
        ),
      );
    } else {
      parts.push(
        format(
          t({
            comment: 'Footer: prompt tokens (e.g. 1.21M) and the percentage read from the cache',
          })`${prompt} prompt (${share}% cached)`,
        ),
      );
    }
  }
  if (totals.out > 0) {
    const out = compactNumber(totals.out);
    parts.push(format(t({ comment: 'Footer: output tokens, e.g. "18.4k out"' })`${out} out`));
  }
  // The cost, `+` when some shown exchange has no price.
  if (totals.cost > 0) parts.push(`${formatCost(totals.cost)}${totals.unpriced ? '+' : ''}`);
  if (totals.callMs > 0) {
    const calls = formatSeconds(totals.callMs);
    parts.push(
      format(
        t({ comment: 'Footer: time spent in LLM calls, e.g. "3m12s in calls"' })`${calls} in calls`,
      ),
    );
  }
  return parts.join(' · ');
}

// ---------------------------------------------------------------------------
// The filter box (LTV-AREQ3)
// ---------------------------------------------------------------------------

export const TRAFFIC_FILTER_KEYS = [
  'thread',
  'model',
  'state',
  'tool',
  'status',
  'stop',
  'api',
  'has',
  'kind',
  'body',
  'tokens',
  'prompt',
  'out',
  'cost',
  'dur',
  'size',
] as const;
export type TrafficFilterKey = (typeof TRAFFIC_FILTER_KEYS)[number];

/**
 * The traffic's filter language: the sidebars' parser and completion over
 * these keys. `#` is the thread, `@` the model (not the account, so account
 * names stay out of the box) and `!` the state; numeric keys compare.
 */
export const trafficFilterSpec: FilterLanguageSpec = {
  keys: TRAFFIC_FILTER_KEYS,
  sigils: { '#': 'thread', '@': 'model', '!': 'state' },
  // Getters, formatted when read; the lists of bare values (state, api, has)
  // are filter syntax and stay as they are.
  describe: {
    get thread() {
      return format(t`Thread: main, sub-agent-1, aux (#)`);
    },
    get model() {
      return format(t`Model name (@)`);
    },
    state: 'error, incomplete, partial, complete (!)',
    get tool() {
      return format(t`A tool called or answered`);
    },
    get status() {
      return format(t`HTTP status or class: 529, 5xx`);
    },
    get stop() {
      return format(t`Stop reason: max_tokens, tool_use`);
    },
    api: 'anthropic-messages, openai-responses, openai-chat, gemini',
    has: 'thinking, tool_error, tools, cache_write',
    get kind() {
      return format(t`inference (default) or other`);
    },
    get body() {
      return format(t`Search the request and response bodies (server)`);
    },
    get tokens() {
      return format(t`Prompt and output tokens: tokens:>50k`);
    },
    get prompt() {
      return format(t`Prompt tokens: prompt:>100k`);
    },
    get out() {
      return format(t`Output tokens: out:>2k`);
    },
    get cost() {
      return format(t`API-equivalent cost: cost:>0.05`);
    },
    get dur() {
      return format(t`Duration: dur:>10s`);
    },
    get size() {
      return format(t`Request and response bytes: size:>1mb`);
    },
  },
  enumerations: {
    state: ['complete', 'incomplete', 'error', 'partial'],
    kind: ['inference', 'other'],
    has: ['thinking', 'tool_error', 'tools', 'cache_write', 'reasoning'],
  },
  numeric: {
    tokens: 'count',
    prompt: 'count',
    out: 'count',
    cost: 'usd',
    dur: 'duration',
    size: 'bytes',
  },
};

export function parseTrafficQuery(text: string): ParsedFilterQuery {
  return parseFilterQuery(text, trafficFilterSpec);
}

/** The server's body search of a query: its `body:` values and its free words. */
export function bodySearchOf(query: ParsedFilterQuery): string {
  const body = query.clauses
    .filter(clause => clause.key === 'body' && !clause.negated)
    .flatMap(clause => clause.values);
  return body.join(' ').trim();
}

/** Whether the query asks for non-inference traffic (`kind:other`, `kind:inference,other`). */
export function includesOther(query: ParsedFilterQuery): boolean {
  return query.clauses.some(
    clause => clause.key === 'kind' && !clause.negated && clause.values.includes('other'),
  );
}

const normalizeThread = (text: string) => text.toLowerCase().replace(/[\s_]+/g, '-');

function clauseHit(clause: FilterClause, row: TrafficRow, qMatches: TrafficSearchResult | null) {
  const s = row.summary;
  const has = (values: readonly string[], fields: readonly (string | undefined)[]) =>
    values.some(value =>
      fields.some(
        field => field !== undefined && field.toLowerCase().includes(value.toLowerCase()),
      ),
    );
  if (clause.comparison) {
    const prompt = row.prompt?.total;
    const out = s.usage?.outputTokens;
    const actual: Record<string, number | undefined> = {
      prompt,
      out,
      tokens: prompt !== undefined || out !== undefined ? (prompt ?? 0) + (out ?? 0) : undefined,
      cost: s.costUsd,
      dur: s.durationMs,
      size: s.requestBytes + s.responseBytes,
    };
    return compareNumeric(clause.comparison, actual[clause.key]);
  }
  switch (clause.key) {
    case 'thread': {
      const label = normalizeThread(row.thread?.label ?? '');
      const kind = row.thread?.kind === 'auxiliary' ? 'aux' : (row.thread?.kind ?? '');
      return clause.values.some(value => {
        const v = normalizeThread(value);
        return label === v || label.startsWith(v) || kind === v || s.threadId === value;
      });
    }
    case 'model':
      return has(clause.values, [s.model, modelLabel(s.model)]);
    case 'state':
      return clause.values.includes(s.state);
    case 'tool':
      return has(
        clause.values,
        (s.toolCalls ?? []).map(call => call.name),
      );
    case 'status':
      return clause.values.some(value => {
        const v = value.toLowerCase();
        const status = s.status !== undefined ? String(s.status) : '';
        if (/^\dxx$/.test(v)) return status.startsWith(v.charAt(0));
        return status === v || s.state === v;
      });
    case 'stop':
      return has(clause.values, [s.stopReason]);
    case 'api':
      return has(clause.values, [s.api]);
    case 'has':
      return clause.values.some(value => {
        switch (value) {
          case 'tools':
            return (s.toolCalls ?? []).length > 0;
          case 'cache_write':
            return (s.usage?.cacheWriteTokens ?? 0) > 0;
          case 'thinking':
          case 'reasoning':
            return (s.usage?.reasoningTokens ?? 0) > 0;
          case 'tool_error':
            return s.state === 'error';
          default:
            return false;
        }
      });
    case 'kind': {
      const other = !s.inference || row.thread?.kind === 'other';
      return clause.values.includes(other ? 'other' : 'inference');
    }
    case 'body':
      // The server searched the bodies; one that arrived after it is matched on its summary.
      if (qMatches?.searched.has(s.id)) return qMatches.matched.has(s.id);
      return has(clause.values, [s.preview, ...(s.toolCalls ?? []).map(call => call.name)]);
    default:
      return true;
  }
}

/**
 * Whether a row passes the query. Non-inference traffic is hidden unless the
 * query names it (`kind:other`); free words match the summary fields and the
 * preview.
 */
export function rowMatches(
  row: TrafficRow,
  query: ParsedFilterQuery,
  qMatches: TrafficSearchResult | null,
): boolean {
  const other = !row.summary.inference || row.thread?.kind === 'other';
  const kindClause = query.clauses.some(clause => clause.key === 'kind');
  if (other && !kindClause) return false;
  for (const clause of query.clauses) {
    const hit = clauseHit(clause, row, qMatches);
    if (clause.negated ? hit : !hit) return false;
  }
  const words = query.freeText.toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length > 0) {
    const s = row.summary;
    const hay = [
      s.preview,
      s.model ?? '',
      modelLabel(s.model),
      row.thread?.label ?? '',
      s.stopReason ?? '',
      String(s.status ?? ''),
      ...(s.toolCalls ?? []).map(call => call.name),
    ]
      .join('\n')
      .toLowerCase();
    if (!words.every(word => hay.includes(word))) return false;
  }
  return true;
}

/**
 * A quick chip's term toggled in the query: added when absent, removed when
 * present. A term that lists the chip's values among others (`!error,partial`
 * for `!error`) holds it too: toggling it off drops just those values
 * (`!partial`).
 */
export function toggleTerm(text: string, term: string): string {
  const parsed = parseTrafficQuery(text);
  const target = parseTrafficQuery(term).terms[0];
  if (!target || target.type !== 'filter') return text;
  const present = parsed.terms.find(
    term =>
      term.type === 'filter' &&
      term.key === target.key &&
      term.negated === target.negated &&
      target.values.every(value => term.values.includes(value)),
  );
  if (present && present.type === 'filter') {
    const rest = present.values.filter(value => !target.values.includes(value));
    const written = text.slice(present.start, present.end);
    const listed = present.values.join(',');
    const replacement =
      rest.length > 0 && written.endsWith(listed)
        ? `${written.slice(0, written.length - listed.length)}${rest.join(',')}`
        : '';
    if (rest.length === 0 || replacement) {
      return (text.slice(0, present.start) + replacement + text.slice(present.end))
        .replace(/ {2,}/g, ' ')
        .trim();
    }
  }
  return text.trim() ? `${text.trim()} ${term}` : term;
}

/** Whether the query holds the term (a chip's pressed state). */
export function hasTerm(text: string, term: string): boolean {
  return toggleTerm(text, term) !== (text.trim() ? `${text.trim()} ${term}` : term);
}

/** The thread values `t` cycles through, then back to none (the TUI's `t`). */
export function cycleThread(text: string, threads: readonly LlmTrafficThread[]): string {
  const parsed = parseTrafficQuery(text);
  const current = parsed.terms.find(
    term => term.type === 'filter' && term.key === 'thread' && !term.negated,
  );
  const labels = threads
    .filter(thread => thread.kind !== 'other')
    .map(thread => normalizeThread(thread.label));
  const without = current
    ? (text.slice(0, current.start) + text.slice(current.end)).replace(/ {2,}/g, ' ').trim()
    : text.trim();
  const at =
    current && current.type === 'filter'
      ? labels.indexOf(normalizeThread(current.values[0] ?? ''))
      : -1;
  const next = labels[at + 1];
  if (!next) return without;
  return without ? `${without} thread:${next}` : `thread:${next}`;
}

/** The filter box's completion language: the keys and the values the rows carry. */
export function trafficCompletionLanguage(
  rows: readonly TrafficRow[],
  threads: readonly LlmTrafficThread[],
): FilterCompletionLanguage {
  const counts = (values: (string | undefined)[]): Candidate[] => {
    const byValue = new Map<string, number>();
    for (const value of values) if (value) byValue.set(value, (byValue.get(value) ?? 0) + 1);
    return [...byValue]
      .map(([value, count]) => ({ value, count }))
      .sort((a, b) => b.count - a.count || a.value.localeCompare(b.value));
  };
  const candidates: Partial<Record<TrafficFilterKey, Candidate[]>> = {
    thread: threads
      .filter(thread => thread.kind !== 'other')
      .map(thread => ({ value: normalizeThread(thread.label), count: thread.exchangeCount })),
    model: counts(rows.map(row => row.summary.model)),
    tool: counts(rows.flatMap(row => (row.summary.toolCalls ?? []).map(call => call.name))),
    status: counts(rows.map(row => (row.summary.status ? String(row.summary.status) : undefined))),
    stop: counts(rows.map(row => row.summary.stopReason)),
    api: counts(rows.map(row => row.summary.api)),
    state: trafficFilterSpec.enumerations!['state']!.map(value => ({ value })),
    kind: trafficFilterSpec.enumerations!['kind']!.map(value => ({ value })),
    has: trafficFilterSpec.enumerations!['has']!.map(value => ({ value })),
    prompt: [{ value: '>50k' }, { value: '>100k' }],
    dur: [{ value: '>10s' }, { value: '>30s' }],
    cost: [{ value: '>0.05' }, { value: '>0.5' }],
    size: [{ value: '>100kb' }, { value: '>1mb' }],
  };
  return {
    keys: TRAFFIC_FILTER_KEYS,
    describe: key => trafficFilterSpec.describe?.[key],
    sigils: trafficFilterSpec.sigils,
    parse: text => parseTrafficQuery(text),
    negatable: () => true,
    candidates: key => candidates[key as TrafficFilterKey] ?? [],
    fixedOrder: key =>
      key in (trafficFilterSpec.enumerations ?? {}) || key in (trafficFilterSpec.numeric ?? {}),
    canonical: text => canonicalFilterQuery(text, parseTrafficQuery(text).terms),
  };
}
