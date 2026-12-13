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

import { format, t } from '../l10n';
import {
  desugarFilterTerm,
  type FilterQueryError,
  type FilterQuerySpan,
  type FilterSigil,
} from './filter-language.js';
import {
  HISTORY_SIGILS,
  canonicalHistoryQuery,
  HISTORY_HAS_VALUES,
  HISTORY_KIND_VALUES,
  HISTORY_ORIGIN_VALUES,
  HISTORY_QUERY_KEYS,
  formatHistoryQueryValue,
  parseHistoryQuery,
  type HistoryQueryError,
  type HistoryQueryKey,
  type HistoryQueryParseOptions,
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

/** The help texts the history search and the session search both show. */
export type SharedFilterHelp =
  | 'kind'
  | 'account'
  | 'profile'
  | 'origin'
  | 'model'
  | 'after'
  | 'before'
  | 'kind:coding'
  | 'origin:human'
  | 'origin:ask'
  | 'has:citations'
  | 'has:attachments'
  | 'date:7d'
  | 'date:30d'
  | 'date:1y';

/**
 * A help text both filter languages show (a key's or a value's description,
 * a date starting point's), in the current locale: one message each.
 */
export function sharedFilterHelp(id: SharedFilterHelp): string {
  switch (id) {
    case 'kind':
      return format(t`Coding session or chat`);
    case 'account':
      return format(t`Account email or handle`);
    case 'profile':
      return format(t`Browser profile`);
    case 'origin':
      return format(t`Human chat or agent consultation (ask)`);
    case 'model':
      return format(t`Model id prefix`);
    case 'after':
      return format(t`Updated on or after a date`);
    case 'before':
      return format(t`Updated before a date`);
    case 'kind:coding':
      return format(t`Coding sessions`);
    case 'origin:human':
      return format(t`Started by a person`);
    case 'origin:ask':
      return format(t`Agent consultations (ah ask)`);
    case 'has:citations':
      return format(t`A turn cites sources`);
    case 'has:attachments':
      return format(t`A turn has an attachment`);
    case 'date:7d':
      return format(t`7 days ago`);
    case 'date:30d':
      return format(t`30 days ago`);
    case 'date:1y':
      return format(t`A year ago`);
  }
}

/** One-line description of each key, shown beside it in the popup (getters, read in the current locale). */
export const HISTORY_KEY_DESCRIPTIONS: Record<HistoryQueryKey, string> = {
  get kind() {
    return sharedFilterHelp('kind');
  },
  get provider() {
    return format(t`Provider or coding agent; -provider: excludes`);
  },
  get account() {
    return sharedFilterHelp('account');
  },
  get profile() {
    return sharedFilterHelp('profile');
  },
  get origin() {
    return sharedFilterHelp('origin');
  },
  get model() {
    return sharedFilterHelp('model');
  },
  get after() {
    return sharedFilterHelp('after');
  },
  get before() {
    return sharedFilterHelp('before');
  },
  get has() {
    return format(t`Turns with citations or attachments`);
  },
};

/** The description of an enumerated value (`kind:chat`), or `undefined`. */
function enumDescription(key: string, value: string): string | undefined {
  switch (`${key}:${value}`) {
    case 'kind:coding':
      return sharedFilterHelp('kind:coding');
    case 'kind:chat':
      return format(t`Chats (human only unless origin: is given)`);
    case 'origin:human':
      return sharedFilterHelp('origin:human');
    case 'origin:ask':
      return sharedFilterHelp('origin:ask');
    case 'has:citations':
      return sharedFilterHelp('has:citations');
    case 'has:attachments':
      return sharedFilterHelp('has:attachments');
    default:
      return undefined;
  }
}

/** Chat providers offered even before any of their sessions exist. */
const KNOWN_CHAT_PROVIDERS = ['chatgpt', 'claude', 'gemini', 'grok'] as const;

/** Where the cursor is, as far as completion is concerned. */
export type HistoryCompletionContext =
  | {
      type: 'key';
      /** The typed key prefix, without the `-` (or the `?`). */
      prefix: string;
      negated: boolean;
      /** Opened by `?` (the operator's key menu): every key is offered. */
      menu?: boolean;
      /** Range of the term to replace with `key:`. */
      start: number;
      end: number;
    }
  | {
      type: 'value';
      key: string;
      negated: boolean;
      /** The typed part of the current alternative, unquoted. */
      prefix: string;
      /** Range of the current alternative (including an opening quote). */
      start: number;
      end: number;
      /** The term's other alternatives, which are not offered again. */
      siblings: string[];
      /**
       * A sigil or `?key:` term: accepting a value writes the term out in
       * canonical form from here (`#ma` → `branch:manager-ux`).
       */
      canonical?: { start: number; prefix: string; valueStart: number };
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

/** A term as completion needs it: its span, its text, its error if invalid. */
type CompletionTerm = FilterQuerySpan & {
  type: string;
  text: string;
  error?: HistoryQueryError | FilterQueryError;
};

function termAt<T extends FilterQuerySpan>(terms: readonly T[], cursor: number): T | null {
  return terms.find(term => term.start <= cursor && cursor <= term.end) ?? null;
}

/**
 * What completion needs of a sidebar's filter language: its keys and their
 * descriptions, its sigils, its parse, what it negates, and the values of
 * each key. The history search's is {@link historyCompletionLanguage}; the
 * changes filter's is built over the shared {@link FilterLanguageSpec}.
 */
export interface FilterCompletionLanguage {
  keys: readonly string[];
  describe: (key: string) => string | undefined;
  sigils: Partial<Record<FilterSigil, string>>;
  parse: (text: string) => { terms: readonly CompletionTerm[] };
  negatable: (key: string) => boolean;
  /** The values offered for `key` (`text` is the whole query, for narrowing). */
  candidates: (key: string, text: string) => Candidate[];
  /** Whether `key`'s values keep their order (enumerations) instead of ranking by count. */
  fixedOrder: (key: string) => boolean;
  /** The query in canonical form (the box shows it once it loses focus). */
  canonical: (text: string) => string;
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
 * Determines what completion applies at `cursor` in `text`: a key (typed, or
 * the `?` menu), a value of a known key (after `key:`, `?key:` or a sigil), or
 * nothing (whitespace, free text that prefixes no key, a quoted phrase, an
 * unknown key, or a cursor inside the `key:` part).
 */
export function filterCompletionContext(
  text: string,
  cursor: number,
  language: FilterCompletionLanguage,
): HistoryCompletionContext | null {
  const term = termAt(language.parse(text).terms, cursor);
  if (!term) return null;
  const typed = text.slice(term.start, cursor);

  // The shortcuts: `?` (the key menu), `?key:` and the sigils (values).
  const sugar = desugarFilterTerm(term.text, language.sigils);
  if (sugar.kind === 'pending') {
    return {
      type: 'key',
      prefix: sugar.keyPrefix.toLowerCase(),
      negated: sugar.negated,
      menu: true,
      start: term.start,
      end: term.end,
    };
  }
  if (sugar.prefix !== '') {
    if (cursor < term.start + sugar.typedPrefixLength) return null;
    const m = VALUE_TERM.exec(sugar.text);
    const key = (m?.[2] ?? '').toLowerCase();
    if (!m || !language.keys.includes(key)) return null;
    const value = valueContext(
      term.text.slice(sugar.typedPrefixLength),
      cursor - term.start - sugar.typedPrefixLength,
      term.start + sugar.typedPrefixLength,
    );
    if (!value) return null;
    return {
      type: 'value',
      key,
      negated: m[1] === '-',
      ...value,
      canonical: {
        start: term.start,
        prefix: sugar.prefix,
        valueStart: term.start + sugar.typedPrefixLength,
      },
    };
  }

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
  if (!language.keys.includes(key)) return null;
  const valueStart = term.start + m[0].length;
  if (cursor < valueStart) return null;
  const value = valueContext(term.text.slice(m[0].length), cursor - valueStart, valueStart);
  if (!value) return null;
  return { type: 'value', key, negated: m[1] === '-', ...value };
}

/** The alternative of `valueText` at `offset`: its typed part, its span, the others. */
function valueContext(
  valueText: string,
  offset: number,
  valueStart: number,
): { prefix: string; start: number; end: number; siblings: string[] } | null {
  const segments = splitAlternatives(valueText);
  const index = segments.findIndex(s => s.start <= offset && offset <= s.end);
  const current = segments[index];
  if (!current) return null;
  // Only the part of the alternative before the cursor narrows the list.
  const typedValue = splitAlternatives(valueText.slice(current.start, offset))[0];
  return {
    prefix: typedValue?.value ?? '',
    start: valueStart + current.start,
    end: valueStart + current.end,
    siblings: segments.filter((_, i) => i !== index).map(s => s.value),
  };
}

/** The history search's {@link filterCompletionContext}. */
export function historyCompletionContext(
  text: string,
  cursor: number,
  options: HistoryQueryParseOptions = {},
): HistoryCompletionContext | null {
  return filterCompletionContext(
    text,
    cursor,
    historyCompletionLanguage(emptyHistoryFacets(), options),
  );
}

export interface Candidate {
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
  key: HistoryQueryKey,
  text: string,
  facets: HistoryFacets,
  options: HistoryQueryParseOptions,
): Candidate[] {
  const enumerated = (values: readonly string[]): Candidate[] =>
    values.map(v => {
      const detail = enumDescription(key, v);
      return detail ? { value: v, detail } : { value: v };
    });
  switch (key) {
    case 'kind':
      return enumerated(HISTORY_KIND_VALUES);
    case 'origin':
      return enumerated(HISTORY_ORIGIN_VALUES);
    case 'has':
      return enumerated(HISTORY_HAS_VALUES);
    case 'after':
    case 'before':
      return [
        { value: '7d', detail: sharedFilterHelp('date:7d') },
        { value: '30d', detail: sharedFilterHelp('date:30d') },
        { value: '1y', detail: sharedFilterHelp('date:1y') },
        {
          value: localDate(options.now ?? new Date(), options.timeZone),
          detail: format(t({ ctx: 'a date starting point' })`Today`),
        },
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
      const entries = key === 'account' ? facets.accounts : facets.profiles;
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
 * The completion items at `cursor` in a sidebar's language, and the error of
 * the invalid term under it. Keys are offered in canonical order (every key
 * after `?`; accepting one writes `key:` without the `?`); values as described
 * in the module comment. An item whose insertion would leave the text
 * unchanged (the value is already fully typed) is not offered.
 */
export function computeFilterCompletions(
  text: string,
  cursor: number,
  language: FilterCompletionLanguage,
  limit = 8,
): HistoryCompletionResult {
  const term = termAt(language.parse(text).terms, cursor);
  const error = term?.type === 'invalid' && term.error ? (term.error as HistoryQueryError) : null;
  const context = filterCompletionContext(text, cursor, language);
  if (!context) return { context, items: [], error };

  let items: HistoryCompletionItem[];
  if (context.type === 'key') {
    const keys = language.keys.filter(
      k => k.startsWith(context.prefix) && (!context.negated || language.negatable(k)),
    );
    items = keys.map(k => {
      const item: HistoryCompletionItem = {
        kind: 'key',
        label: `${context.negated ? '-' : ''}${k}:`,
        insertText: `${context.negated ? '-' : ''}${k}:`,
        start: context.start,
        end: context.end,
      };
      const detail = language.describe(k);
      if (detail !== undefined) item.detail = detail;
      return item;
    });
  } else {
    const candidates = language.candidates(context.key, text);
    const ranked = language.fixedOrder(context.key)
      ? rankFixed(candidates, context.prefix, context.siblings)
      : rankHistoryCompletionCandidates(candidates, context.prefix, context.siblings);
    const current = text.slice(context.canonical?.start ?? context.start, context.end);
    // A shortcut term is written out in canonical form with the value.
    const lead = context.canonical
      ? context.canonical.prefix + text.slice(context.canonical.valueStart, context.start)
      : '';
    items = ranked
      .map(c => {
        const item: HistoryCompletionItem = {
          kind: 'value',
          label: c.value,
          insertText: lead + formatHistoryQueryValue(c.value),
          start: context.canonical?.start ?? context.start,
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

/** The history search's language: its keys, `@` for the provider, the facets' values. */
export function historyCompletionLanguage(
  facets: HistoryFacets,
  options: HistoryQueryParseOptions = {},
): FilterCompletionLanguage {
  return {
    keys: HISTORY_QUERY_KEYS,
    describe: key => HISTORY_KEY_DESCRIPTIONS[key as HistoryQueryKey],
    sigils: HISTORY_SIGILS,
    parse: text => parseHistoryQuery(text, options),
    negatable: key => key === 'provider',
    candidates: (key, text) => valueCandidates(key as HistoryQueryKey, text, facets, options),
    fixedOrder: key => ['kind', 'origin', 'has', 'after', 'before'].includes(key),
    canonical: text => canonicalHistoryQuery(text, options),
  };
}

/** The history search's completions ({@link computeFilterCompletions}). */
export function computeHistoryCompletions(
  text: string,
  cursor: number,
  facets: HistoryFacets,
  options: HistoryCompletionOptions = {},
): HistoryCompletionResult {
  return computeFilterCompletions(
    text,
    cursor,
    historyCompletionLanguage(facets, options),
    options.limit ?? 8,
  );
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
