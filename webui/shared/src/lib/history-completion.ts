// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Completion for the history-sidebar search box.
 *
 * Implements "Search box" of `specs/Encrypted-Chat-History-Database.md`,
 * section "Filter language and advanced search in the history sidebar":
 *
 * - typing a key prefix at the start of a term offers the matching keys, each
 *   with a one-line description; accepting one inserts `key:`;
 * - after `key:` it offers that key's values: the enumerations of `kind`,
 *   `origin` and `has`, starting points for `after`/`before`, and facet values
 *   (`GET /api/v1/chat-history/facets`) for the others, ordered by count and
 *   narrowed by what has been typed. Accounts and profiles carry their
 *   provider and are narrowed by any `provider:` filter elsewhere in the
 *   query. After a comma it completes the next alternative;
 * - the error of an invalid term under the cursor is reported alongside.
 *
 * Pure functions of the text, the cursor offset and the facets; the
 * component owns the popup and keyboard handling.
 */

import {
  HISTORY_HAS_VALUES,
  HISTORY_KIND_VALUES,
  HISTORY_ORIGIN_VALUES,
  HISTORY_QUERY_KEYS,
  formatHistoryQueryValue,
  parseHistoryQuery,
  type HistoryQueryError,
  type HistoryQueryKey,
  type HistoryQueryParseOptions,
  type HistoryQueryTerm,
} from './history-query.js';

/** One facet value with the number of sessions carrying it. */
export interface HistoryFacetValue {
  value: string;
  count: number;
}

/** A facet value seen with one provider (accounts and profiles). */
export interface HistoryScopedFacetValue extends HistoryFacetValue {
  provider: string;
}

/** Body of `GET /api/v1/chat-history/facets` (§7.1). */
export interface HistoryFacets {
  providers: HistoryFacetValue[];
  accounts: HistoryScopedFacetValue[];
  profiles: HistoryScopedFacetValue[];
  models: HistoryFacetValue[];
}

export function emptyHistoryFacets(): HistoryFacets {
  return { providers: [], accounts: [], profiles: [], models: [] };
}

function isFacetValue(v: unknown): v is HistoryFacetValue {
  if (typeof v !== 'object' || v === null) return false;
  const r = v as Record<string, unknown>;
  return typeof r['value'] === 'string' && typeof r['count'] === 'number';
}

function isScopedFacetValue(v: unknown): v is HistoryScopedFacetValue {
  return (
    isFacetValue(v) && typeof (v as unknown as Record<string, unknown>)['provider'] === 'string'
  );
}

/**
 * Validates an untrusted facets response, keeping the well-formed entries of
 * each list and dropping the rest; anything that is not an object yields
 * empty facets.
 */
export function normalizeHistoryFacets(body: unknown): HistoryFacets {
  if (typeof body !== 'object' || body === null) return emptyHistoryFacets();
  const r = body as Record<string, unknown>;
  const list = <T>(v: unknown, guard: (x: unknown) => x is T): T[] =>
    Array.isArray(v) ? v.filter(guard) : [];
  return {
    providers: list(r['providers'], isFacetValue),
    accounts: list(r['accounts'], isScopedFacetValue),
    profiles: list(r['profiles'], isScopedFacetValue),
    models: list(r['models'], isFacetValue),
  };
}

/** One-line description of each key, shown beside it in the popup. */
export const HISTORY_KEY_DESCRIPTIONS: Record<HistoryQueryKey, string> = {
  kind: 'Coding session or chat',
  provider: 'Provider or coding agent; -provider: excludes',
  account: 'Account email or handle',
  profile: 'Browser profile',
  origin: 'Human chat or agent consultation (ask)',
  model: 'Model id prefix',
  after: 'Updated on or after a date',
  before: 'Updated before a date',
  has: 'Turns with citations or attachments',
};

const ENUM_DESCRIPTIONS: Record<string, string> = {
  'kind:coding': 'Coding sessions',
  'kind:chat': 'Chats (human only unless origin: is given)',
  'origin:human': 'Started by a person',
  'origin:ask': 'Agent consultations (ah ask)',
  'has:citations': 'A turn cites sources',
  'has:attachments': 'A turn has an attachment',
};

/** Chat providers offered even before any of their sessions exist. */
const KNOWN_CHAT_PROVIDERS = ['chatgpt', 'claude', 'gemini', 'grok'] as const;

/** Where the cursor is, as far as completion is concerned. */
export type HistoryCompletionContext =
  | {
      type: 'key';
      /** The typed key prefix, without the `-`. */
      prefix: string;
      negated: boolean;
      /** Range of the term to replace with `key:`. */
      start: number;
      end: number;
    }
  | {
      type: 'value';
      key: HistoryQueryKey;
      negated: boolean;
      /** The typed part of the current alternative, unquoted. */
      prefix: string;
      /** Range of the current alternative (including an opening quote). */
      start: number;
      end: number;
      /** The term's other alternatives, which are not offered again. */
      siblings: string[];
    };

export interface HistoryCompletionItem {
  kind: 'key' | 'value';
  /** What the popup shows. */
  label: string;
  /** Description of a key or enumerated value, or an account's provider. */
  detail?: string;
  /** Sessions carrying the value (facet values only). */
  count?: number;
  /** Text that replaces `[start, end)` when the item is accepted. */
  insertText: string;
  start: number;
  end: number;
}

export interface HistoryCompletionResult {
  context: HistoryCompletionContext | null;
  items: HistoryCompletionItem[];
  /** The error of the invalid term under the cursor, if any. */
  error: HistoryQueryError | null;
}

export interface HistoryCompletionOptions extends HistoryQueryParseOptions {
  /** Most items returned; defaults to 8. */
  limit?: number;
}

const KEY_PREFIX = /^(-?)([A-Za-z][A-Za-z0-9_]*)$/;
const VALUE_TERM = /^(-?)([A-Za-z][A-Za-z0-9_]*):/;

function termAt(terms: readonly HistoryQueryTerm[], cursor: number): HistoryQueryTerm | null {
  return terms.find(t => t.start <= cursor && cursor <= t.end) ?? null;
}

interface Segment {
  /** Offsets relative to the start of the value text. */
  start: number;
  end: number;
  /** The segment's text, unquoted and unescaped (an open quote is allowed). */
  value: string;
}

/**
 * Splits a value text at commas outside double quotes, like the parser. Lax:
 * an unclosed quote runs to the end, since the user may still be typing it.
 */
function splitAlternatives(text: string): Segment[] {
  const segments: Segment[] = [];
  let start = 0;
  let value = '';
  let inQuote = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text.charAt(i);
    if (inQuote && ch === '\\' && i + 1 < text.length) {
      value += text.charAt(i + 1);
      i++;
      continue;
    }
    if (ch === '"') {
      inQuote = !inQuote;
      continue;
    }
    if (ch === ',' && !inQuote) {
      segments.push({ start, end: i, value });
      start = i + 1;
      value = '';
      continue;
    }
    value += ch;
  }
  segments.push({ start, end: text.length, value });
  return segments;
}

/**
 * Determines what completion applies at `cursor` in `text`: a key, a value
 * of a known key, or nothing (whitespace, free text that prefixes no key, a
 * quoted phrase, an unknown key, or a cursor inside the `key:` part).
 */
export function historyCompletionContext(
  text: string,
  cursor: number,
  options: HistoryQueryParseOptions = {},
): HistoryCompletionContext | null {
  const term = termAt(parseHistoryQuery(text, options).terms, cursor);
  if (!term) return null;
  const typed = text.slice(term.start, cursor);

  if (!term.text.includes(':')) {
    const m = KEY_PREFIX.exec(typed);
    if (!m) return null;
    return {
      type: 'key',
      prefix: (m[2] ?? '').toLowerCase(),
      negated: m[1] === '-',
      start: term.start,
      end: term.end,
    };
  }

  const m = VALUE_TERM.exec(term.text);
  if (!m) return null;
  const key = (m[2] ?? '').toLowerCase();
  if (!(HISTORY_QUERY_KEYS as readonly string[]).includes(key)) return null;
  const valueStart = term.start + m[0].length;
  if (cursor < valueStart) return null;
  const segments = splitAlternatives(term.text.slice(m[0].length));
  const offset = cursor - valueStart;
  const index = segments.findIndex(s => s.start <= offset && offset <= s.end);
  const current = segments[index];
  if (!current) return null;
  // Only the part of the alternative before the cursor narrows the list.
  const typedValue = splitAlternatives(
    term.text.slice(m[0].length + current.start, m[0].length + offset),
  )[0];
  return {
    type: 'value',
    key: key as HistoryQueryKey,
    negated: m[1] === '-',
    prefix: typedValue?.value ?? '',
    start: valueStart + current.start,
    end: valueStart + current.end,
    siblings: segments.filter((_, i) => i !== index).map(s => s.value),
  };
}

interface Candidate {
  value: string;
  detail?: string;
  count?: number;
}

/**
 * Ranks candidates against a typed prefix: values starting with it first,
 * then values containing it elsewhere, each group by descending count, then
 * by value. Matching ignores case. Values in `exclude` (the term's other
 * alternatives) are dropped. The input order breaks no ties, so the result
 * is deterministic for any facet ordering.
 */
export function rankHistoryCompletionCandidates<T extends Candidate>(
  candidates: readonly T[],
  prefix: string,
  exclude: readonly string[] = [],
): T[] {
  const needle = prefix.toLowerCase();
  const excluded = new Set(exclude.map(v => v.toLowerCase()));
  const scored: { c: T; group: number }[] = [];
  for (const c of candidates) {
    const v = c.value.toLowerCase();
    if (excluded.has(v)) continue;
    const at = v.indexOf(needle);
    if (at < 0) continue;
    scored.push({ c, group: at === 0 ? 0 : 1 });
  }
  scored.sort(
    (a, b) =>
      a.group - b.group ||
      (b.c.count ?? 0) - (a.c.count ?? 0) ||
      (a.c.value < b.c.value ? -1 : a.c.value > b.c.value ? 1 : 0),
  );
  return scored.map(s => s.c);
}

/** Merges facet entries of the same value (case-insensitively), summing counts. */
function mergeScoped(entries: readonly HistoryScopedFacetValue[]): Candidate[] {
  const byValue = new Map<string, { value: string; providers: string[]; count: number }>();
  for (const e of entries) {
    const k = e.value.toLowerCase();
    const existing = byValue.get(k);
    if (existing) {
      existing.count += e.count;
      if (!existing.providers.includes(e.provider)) existing.providers.push(e.provider);
    } else {
      byValue.set(k, { value: e.value, providers: [e.provider], count: e.count });
    }
  }
  return [...byValue.values()].map(e => ({
    value: e.value,
    detail: e.providers.join(', '),
    count: e.count,
  }));
}

/** `YYYY-MM-DD` of the viewer's local date at `now`. */
function localDate(now: Date, timeZone: string | undefined): string {
  // en-CA formats dates as YYYY-MM-DD.
  return new Intl.DateTimeFormat('en-CA', {
    timeZone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  }).format(now);
}

function valueCandidates(
  context: Extract<HistoryCompletionContext, { type: 'value' }>,
  text: string,
  facets: HistoryFacets,
  options: HistoryQueryParseOptions,
): Candidate[] {
  const enumerated = (values: readonly string[]): Candidate[] =>
    values.map(v => {
      const detail = ENUM_DESCRIPTIONS[`${context.key}:${v}`];
      return detail ? { value: v, detail } : { value: v };
    });
  switch (context.key) {
    case 'kind':
      return enumerated(HISTORY_KIND_VALUES);
    case 'origin':
      return enumerated(HISTORY_ORIGIN_VALUES);
    case 'has':
      return enumerated(HISTORY_HAS_VALUES);
    case 'after':
    case 'before':
      return [
        { value: '7d', detail: '7 days ago' },
        { value: '30d', detail: '30 days ago' },
        { value: '1y', detail: 'A year ago' },
        { value: localDate(options.now ?? new Date(), options.timeZone), detail: 'Today' },
      ];
    case 'provider': {
      const seen = new Set(facets.providers.map(p => p.value.toLowerCase()));
      return [
        ...facets.providers.map(p => ({ value: p.value.toLowerCase(), count: p.count })),
        ...KNOWN_CHAT_PROVIDERS.filter(p => !seen.has(p)).map(p => ({ value: p, count: 0 })),
      ];
    }
    case 'model':
      return facets.models.map(m => ({ value: m.value, count: m.count }));
    case 'account':
    case 'profile': {
      // Narrow by the provider filters of the *other* terms: the term being
      // completed is an account/profile term, so it contributes none.
      const { filters } = parseHistoryQuery(text, options);
      const entries = context.key === 'account' ? facets.accounts : facets.profiles;
      const narrowed = entries.filter(e => {
        const p = e.provider.toLowerCase();
        if (filters.provider.length > 0 && !filters.provider.includes(p)) return false;
        return !filters.notProvider.includes(p);
      });
      return mergeScoped(narrowed);
    }
  }
}

/** Ordered rank of enumerations and date starting points: input order, not count. */
function rankFixed(candidates: readonly Candidate[], prefix: string, exclude: readonly string[]) {
  const needle = prefix.toLowerCase();
  const excluded = new Set(exclude.map(v => v.toLowerCase()));
  return candidates.filter(
    c => !excluded.has(c.value.toLowerCase()) && c.value.toLowerCase().startsWith(needle),
  );
}

/**
 * The completion items at `cursor`, and the error of the invalid term under
 * it. Keys are offered in canonical order; values as described in the module
 * comment. An item whose insertion would leave the text unchanged (the value
 * is already fully typed) is not offered.
 */
export function computeHistoryCompletions(
  text: string,
  cursor: number,
  facets: HistoryFacets,
  options: HistoryCompletionOptions = {},
): HistoryCompletionResult {
  const limit = options.limit ?? 8;
  const parsed = parseHistoryQuery(text, options);
  const term = termAt(parsed.terms, cursor);
  const error = term?.type === 'invalid' ? term.error : null;
  const context = historyCompletionContext(text, cursor, options);
  if (!context) return { context, items: [], error };

  let items: HistoryCompletionItem[];
  if (context.type === 'key') {
    const keys = HISTORY_QUERY_KEYS.filter(
      k => k.startsWith(context.prefix) && (!context.negated || k === 'provider'),
    );
    items = keys.map(k => ({
      kind: 'key',
      label: `${context.negated ? '-' : ''}${k}:`,
      detail: HISTORY_KEY_DESCRIPTIONS[k],
      insertText: `${context.negated ? '-' : ''}${k}:`,
      start: context.start,
      end: context.end,
    }));
  } else {
    const candidates = valueCandidates(context, text, facets, options);
    const fixed =
      context.key === 'kind' ||
      context.key === 'origin' ||
      context.key === 'has' ||
      context.key === 'after' ||
      context.key === 'before';
    const ranked = fixed
      ? rankFixed(candidates, context.prefix, context.siblings)
      : rankHistoryCompletionCandidates(candidates, context.prefix, context.siblings);
    const current = text.slice(context.start, context.end);
    items = ranked
      .map(c => {
        const item: HistoryCompletionItem = {
          kind: 'value',
          label: c.value,
          insertText: formatHistoryQueryValue(c.value),
          start: context.start,
          end: context.end,
        };
        if (c.detail !== undefined) item.detail = c.detail;
        if (c.count !== undefined) item.count = c.count;
        return item;
      })
      .filter(item => item.insertText !== current);
  }
  return { context, items: items.slice(0, limit), error };
}

/**
 * Applies an accepted item: the new text and the cursor offset after the
 * inserted text. Accepting only edits the text; it never submits anything.
 */
export function applyHistoryCompletion(
  text: string,
  item: Pick<HistoryCompletionItem, 'insertText' | 'start' | 'end'>,
): { text: string; cursor: number } {
  const next = text.slice(0, item.start) + item.insertText + text.slice(item.end);
  return { text: next, cursor: item.start + item.insertText.length };
}
