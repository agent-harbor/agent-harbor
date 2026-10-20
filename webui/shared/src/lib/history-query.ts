// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Filter language of the history sidebar search box.
 *
 * Implements the query syntax of `specs/Encrypted-Chat-History-Database.md`,
 * section "Filter language and advanced search in the history sidebar". A
 * query is a whitespace-separated sequence of terms; a term is either a
 * `key:value` filter or a free-text word. This module:
 *
 * - parses query text into structured filters, the free text, and one entry
 *   per term with its span (for chip rendering and underlining) and error;
 * - serializes filters (plus free text) back to canonical query text, which
 *   is what the advanced-search panel writes when a control changes;
 * - maps the structured result to the query parameters of
 *   `GET /api/v1/chat-history/sessions`, so the server never parses user
 *   syntax.
 *
 * It has no UI dependencies. Everything that depends on the environment —
 * the viewer's time zone and the current time — is an explicit option, so
 * the parser is deterministic under test.
 *
 * Spans are UTF-16 code-unit offsets into the input (`input.slice(start,
 * end)` is the term), matching DOM selection and `String` indexing.
 */

/** The filter keys of the query language, in canonical serialization order. */
export const HISTORY_QUERY_KEYS = [
  'kind',
  'provider',
  'account',
  'profile',
  'origin',
  'model',
  'after',
  'before',
  'has',
] as const;

export type HistoryQueryKey = (typeof HISTORY_QUERY_KEYS)[number];

/** Values of `kind:` (the `session_kind` column). */
export const HISTORY_KIND_VALUES = ['coding', 'chat'] as const;
export type HistoryKindValue = (typeof HISTORY_KIND_VALUES)[number];

/** Values of `origin:`. `ask` is the `agent_ask` origin kind. */
export const HISTORY_ORIGIN_VALUES = ['human', 'ask'] as const;
export type HistoryOriginValue = (typeof HISTORY_ORIGIN_VALUES)[number];

/** Values of `has:`. */
export const HISTORY_HAS_VALUES = ['citations', 'attachments'] as const;
export type HistoryHasValue = (typeof HISTORY_HAS_VALUES)[number];

/** Machine-readable error categories, one per rule a term can break. */
export type HistoryQueryErrorCode =
  /** `key:` names no key of the language. */
  | 'unknown_key'
  /** A value is not accepted by its key (enumeration, date, comma, stray quote). */
  | 'invalid_value'
  /** `key:` with nothing after it, or an empty comma alternative. */
  | 'missing_value'
  /** A quoted value is not closed before the end of the query. */
  | 'unterminated_quote'
  /** A leading `-` on a key other than `provider`. */
  | 'negation_unsupported'
  /** A comma list, or a repetition, of `after` or `before`. */
  | 'single_value_key';

export interface HistoryQuerySpan {
  /** Offset of the first character of the term (its `-`, if negated). */
  start: number;
  /** Offset one past the last character of the term. */
  end: number;
}

export interface HistoryQueryError extends HistoryQuerySpan {
  code: HistoryQueryErrorCode;
  /** One-line, user-facing explanation, shown in the completion popup. */
  message: string;
}

/** A free-text word, passed to the full-text search unchanged. */
export interface HistoryTextTerm extends HistoryQuerySpan {
  type: 'text';
  text: string;
}

/** A recognized filter, rendered as a chip. */
export interface HistoryFilterTerm extends HistoryQuerySpan {
  type: 'filter';
  text: string;
  key: HistoryQueryKey;
  negated: boolean;
  /** Normalized values: lower-cased for enumerations and `provider`. */
  values: string[];
}

/** A term that breaks a rule; excluded from both filters and free text. */
export interface HistoryInvalidTerm extends HistoryQuerySpan {
  type: 'invalid';
  text: string;
  error: HistoryQueryError;
}

export type HistoryQueryTerm = HistoryTextTerm | HistoryFilterTerm | HistoryInvalidTerm;

/** A resolved `after:` or `before:` bound. */
export interface HistoryDateBound {
  /** Canonical query text of the value: `YYYY-MM-DD` or e.g. `7d`. */
  value: string;
  /** Start of the named local day in the viewer's zone, as RFC 3339 UTC. */
  instant: string;
}

/**
 * The structured filters. Every list holds distinct values in order of first
 * appearance; values of one key are alternatives (OR), different keys
 * combine with AND.
 */
export interface HistoryFilters {
  kind: HistoryKindValue[];
  provider: string[];
  /** Providers excluded with `-provider:`. */
  notProvider: string[];
  account: string[];
  profile: string[];
  origin: HistoryOriginValue[];
  /** Model id prefixes. */
  model: string[];
  /** Inclusive lower bound on `updated_at`. */
  after?: HistoryDateBound;
  /** Exclusive upper bound on `updated_at`. */
  before?: HistoryDateBound;
  has: HistoryHasValue[];
}

export interface ParsedHistoryQuery {
  filters: HistoryFilters;
  /** The free-text words, joined by single spaces, each exactly as typed. */
  freeText: string;
  /** Every term of the input, in order. */
  terms: HistoryQueryTerm[];
  /** The errors of the invalid terms, in order. */
  errors: HistoryQueryError[];
}

export interface HistoryQueryParseOptions {
  /**
   * IANA time zone of the viewer (e.g. `Europe/Sofia`), against which
   * `after`/`before` resolve. Defaults to the runtime's zone.
   */
  timeZone?: string;
  /** The current time, for relative dates. Defaults to `new Date()`. */
  now?: Date;
}

/** Filters with nothing set: the query `""`. */
export function emptyHistoryFilters(): HistoryFilters {
  return {
    kind: [],
    provider: [],
    notProvider: [],
    account: [],
    profile: [],
    origin: [],
    model: [],
    has: [],
  };
}

// =============================================================================
// Tokenizer
// =============================================================================

const WHITESPACE = /\s/;

interface RawTerm extends HistoryQuerySpan {
  text: string;
}

/**
 * Splits the input into terms at whitespace outside double quotes. Inside
 * quotes a backslash escapes the next character, so `\"` does not close the
 * quote. A quote left open extends its term to the last non-whitespace
 * character of the input.
 */
function splitTerms(input: string): RawTerm[] {
  const terms: RawTerm[] = [];
  const length = input.length;
  let i = 0;
  while (i < length) {
    while (i < length && WHITESPACE.test(input.charAt(i))) i++;
    if (i >= length) break;
    const start = i;
    let inQuote = false;
    while (i < length) {
      const ch = input.charAt(i);
      if (inQuote) {
        if (ch === '\\' && i + 1 < length) {
          i += 2;
          continue;
        }
        if (ch === '"') inQuote = false;
      } else {
        if (WHITESPACE.test(ch)) break;
        if (ch === '"') inQuote = true;
      }
      i++;
    }
    // An open quote ran to the end of the input; trailing whitespace is not
    // part of the term, so the span and the free text stay stable when the
    // query is re-serialized (which drops trailing whitespace).
    let end = i;
    while (inQuote && end > start && WHITESPACE.test(input.charAt(end - 1))) end--;
    terms.push({ start, end, text: input.slice(start, end) });
  }
  return terms;
}

/**
 * A filter term is an optional `-`, then a key (a letter followed by letters,
 * digits or `_`), then `:`. Anything else — including a term starting with a
 * quote, or with a digit like `12:30` — is free text.
 */
const FILTER_TERM = /^(-?)([A-Za-z][A-Za-z0-9_]*):/;

type TermFailure = { code: HistoryQueryErrorCode; message: string };
type ValuesResult = { ok: true; values: string[] } | ({ ok: false } & TermFailure);

/**
 * Parses the value part of a filter term (after `key:`) into its comma
 * alternatives. An alternative is a run of characters other than `,` and `"`,
 * or a double-quoted string with `\"` and `\\` escapes.
 *
 * A comma inside a value is rejected rather than accepted: the REST API
 * receives alternatives comma-joined, so a value containing one could not be
 * transmitted unambiguously (recorded in the spec).
 */
function parseValues(key: string, text: string): ValuesResult {
  const values: string[] = [];
  const length = text.length;
  let i = 0;
  for (;;) {
    let value = '';
    if (text.charAt(i) === '"') {
      i++;
      let closed = false;
      while (i < length) {
        const ch = text.charAt(i);
        if (ch === '\\' && i + 1 < length) {
          value += text.charAt(i + 1);
          i += 2;
          continue;
        }
        if (ch === '"') {
          closed = true;
          i++;
          break;
        }
        value += ch;
        i++;
      }
      if (!closed) {
        return { ok: false, code: 'unterminated_quote', message: `Unclosed quote in ${key}:` };
      }
      if (i < length && text.charAt(i) !== ',') {
        return {
          ok: false,
          code: 'invalid_value',
          message: `Unexpected text after the closing quote in ${key}:`,
        };
      }
      if (value.includes(',')) {
        return {
          ok: false,
          code: 'invalid_value',
          message: `A ${key} value cannot contain a comma`,
        };
      }
    } else {
      while (i < length && text.charAt(i) !== ',') {
        const ch = text.charAt(i);
        if (ch === '"') {
          return {
            ok: false,
            code: 'invalid_value',
            message: `Quote a ${key} value as a whole: ${key}:"…"`,
          };
        }
        value += ch;
        i++;
      }
    }
    if (value.trim() === '') {
      return { ok: false, code: 'missing_value', message: `Empty ${key} value` };
    }
    values.push(value);
    if (i >= length) return { ok: true, values };
    // text.charAt(i) is a comma: another alternative follows.
    i++;
    if (i >= length) {
      return { ok: false, code: 'missing_value', message: `Empty ${key} value after the comma` };
    }
  }
}

// =============================================================================
// Dates in the viewer's time zone
// =============================================================================

const DAY_MS = 86_400_000;
const MIN_YEAR = 1970;
const MAX_YEAR = 9999;
const ABSOLUTE_DATE = /^(\d{4})-(\d{2})-(\d{2})$/;
const RELATIVE_DATE = /^(\d{1,4})([dwmy])$/i;

interface CivilDate {
  year: number;
  month: number; // 1-12
  day: number;
}

interface WallClock extends CivilDate {
  hour: number;
  minute: number;
  second: number;
}

const formatterCache = new Map<string, Intl.DateTimeFormat>();

/**
 * Returns a formatter that renders an instant as wall-clock fields in
 * `timeZone`. Throws a `RangeError` for a name the runtime's IANA database
 * does not know: an invalid zone is a caller bug, not a user error.
 */
function zoneFormatter(timeZone: string): Intl.DateTimeFormat {
  const cached = formatterCache.get(timeZone);
  if (cached) return cached;
  let formatter: Intl.DateTimeFormat;
  try {
    formatter = new Intl.DateTimeFormat('en-US', {
      timeZone,
      hourCycle: 'h23',
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
  } catch (cause) {
    throw new RangeError(`Unknown IANA time zone: ${timeZone}`, { cause });
  }
  formatterCache.set(timeZone, formatter);
  return formatter;
}

function wallClockAt(instantMs: number, timeZone: string): WallClock {
  const fields: Record<string, number> = {};
  for (const part of zoneFormatter(timeZone).formatToParts(new Date(instantMs))) {
    if (part.type !== 'literal') fields[part.type] = Number(part.value);
  }
  return {
    year: fields['year'] ?? NaN,
    month: fields['month'] ?? NaN,
    day: fields['day'] ?? NaN,
    hour: fields['hour'] ?? NaN,
    minute: fields['minute'] ?? NaN,
    second: fields['second'] ?? NaN,
  };
}

/** The wall clock expressed as if it were UTC, in milliseconds. */
function wallClockMs(w: WallClock): number {
  return Date.UTC(w.year, w.month - 1, w.day, w.hour, w.minute, w.second);
}

/** UTC offset of `timeZone` at the given instant, in milliseconds. */
function offsetMsAt(instantMs: number, timeZone: string): number {
  const wholeSecond = instantMs - (((instantMs % 1000) + 1000) % 1000);
  return wallClockMs(wallClockAt(wholeSecond, timeZone)) - wholeSecond;
}

/**
 * The first instant of a local calendar day in `timeZone`.
 *
 * Local midnight maps to one instant on most days. Where a DST transition
 * falls at midnight it maps to none (clocks jump from 23:59:59 to 01:00 —
 * the day starts at the transition) or two (clocks fall back to 23:00 — the
 * day starts at the earlier one). Both offsets around the day are tried,
 * which covers every case.
 */
function startOfLocalDay(date: CivilDate, timeZone: string): number {
  const wall = Date.UTC(date.year, date.month - 1, date.day);
  const first = wall - offsetMsAt(wall, timeZone);
  const second = wall - offsetMsAt(first, timeZone);
  const candidates = first === second ? [first] : [first, second];
  const exact = candidates.filter(c => wallClockMs(wallClockAt(c, timeZone)) === wall);
  // No exact match: midnight is skipped, and the later candidate is the
  // transition instant, i.e. the first instant that belongs to the day.
  return exact.length > 0 ? Math.min(...exact) : Math.max(...candidates);
}

function daysInMonth(year: number, month: number): number {
  return new Date(Date.UTC(year, month, 0)).getUTCDate();
}

/** Calendar arithmetic on a civil date; months and years clamp the day. */
function subtractFromDate(date: CivilDate, amount: number, unit: string): CivilDate {
  if (unit === 'd' || unit === 'w') {
    const days = unit === 'w' ? amount * 7 : amount;
    const shifted = new Date(Date.UTC(date.year, date.month - 1, date.day) - days * DAY_MS);
    return {
      year: shifted.getUTCFullYear(),
      month: shifted.getUTCMonth() + 1,
      day: shifted.getUTCDate(),
    };
  }
  const totalMonths = date.year * 12 + (date.month - 1) - (unit === 'y' ? amount * 12 : amount);
  const year = Math.floor(totalMonths / 12);
  const month = totalMonths - year * 12 + 1;
  return { year, month, day: Math.min(date.day, daysInMonth(year, month)) };
}

function formatInstant(instantMs: number): string {
  return new Date(instantMs).toISOString().replace(/\.\d{3}Z$/, 'Z');
}

type DateResult = { ok: true; bound: HistoryDateBound } | ({ ok: false } & TermFailure);

/**
 * Resolves an `after`/`before` value to the start of a local day:
 * `YYYY-MM-DD` names the day; `Nd`, `Nw`, `Nm`, `Ny` name the day N days,
 * weeks, months or years before today (today being the viewer's local date
 * at `now`). `after` compares inclusively and `before` exclusively against
 * that instant, so `after:2026-10-01 before:2026-11-01` is October.
 */
function resolveDate(key: string, raw: string, now: Date, timeZone: string): DateResult {
  let date: CivilDate;
  let canonical: string;
  const absolute = ABSOLUTE_DATE.exec(raw);
  const relative = absolute ? null : RELATIVE_DATE.exec(raw);
  if (absolute) {
    date = { year: Number(absolute[1]), month: Number(absolute[2]), day: Number(absolute[3]) };
    const validDay =
      date.month >= 1 &&
      date.month <= 12 &&
      date.day >= 1 &&
      date.day <= daysInMonth(date.year, date.month);
    if (!validDay) {
      return { ok: false, code: 'invalid_value', message: `${raw} is not a calendar date` };
    }
    canonical = raw;
  } else if (relative) {
    const amount = Number(relative[1]);
    const unit = (relative[2] ?? 'd').toLowerCase();
    const today = wallClockAt(now.getTime(), timeZone);
    date = subtractFromDate(today, amount, unit);
    canonical = `${amount}${unit}`;
  } else {
    return {
      ok: false,
      code: 'invalid_value',
      message: `${key}: takes YYYY-MM-DD or a relative age such as 7d, 4w, 6m, 1y`,
    };
  }
  if (date.year < MIN_YEAR || date.year > MAX_YEAR) {
    return {
      ok: false,
      code: 'invalid_value',
      message: `${key}:${raw} is outside ${MIN_YEAR}-${MAX_YEAR}`,
    };
  }
  return {
    ok: true,
    bound: { value: canonical, instant: formatInstant(startOfLocalDay(date, timeZone)) },
  };
}

// =============================================================================
// Parser
// =============================================================================

function isKey(key: string): key is HistoryQueryKey {
  return (HISTORY_QUERY_KEYS as readonly string[]).includes(key);
}

function enumerationFor(key: HistoryQueryKey): readonly string[] | null {
  switch (key) {
    case 'kind':
      return HISTORY_KIND_VALUES;
    case 'origin':
      return HISTORY_ORIGIN_VALUES;
    case 'has':
      return HISTORY_HAS_VALUES;
    default:
      return null;
  }
}

/** Appends values not yet present; `account`/`profile` compare case-insensitively. */
function addDistinct(list: string[], values: readonly string[], ignoreCase: boolean): void {
  const norm = (v: string) => (ignoreCase ? v.toLowerCase() : v);
  for (const value of values) {
    if (!list.some(existing => norm(existing) === norm(value))) list.push(value);
  }
}

type FilterResult =
  | { ok: true; key: HistoryQueryKey; negated: boolean; values: string[]; bound?: HistoryDateBound }
  | ({ ok: false } & TermFailure);

/** Validates one filter term against the rules of its key. */
function parseFilterTerm(
  match: RegExpExecArray,
  text: string,
  filters: HistoryFilters,
  now: Date,
  timeZone: string,
): FilterResult {
  const negated = match[1] === '-';
  const typedKey = match[2] ?? '';
  const key = typedKey.toLowerCase();
  if (!isKey(key)) {
    return { ok: false, code: 'unknown_key', message: `Unknown filter key "${typedKey}"` };
  }
  if (negated && key !== 'provider') {
    return {
      ok: false,
      code: 'negation_unsupported',
      message: `Only provider: can be negated; -${key}: is not supported`,
    };
  }
  const valueText = text.slice(match[0].length);
  if (valueText === '') {
    return { ok: false, code: 'missing_value', message: `${key}: needs a value` };
  }
  const parsed = parseValues(key, valueText);
  if (!parsed.ok) return parsed;

  if (key === 'after' || key === 'before') {
    if (parsed.values.length > 1) {
      return { ok: false, code: 'single_value_key', message: `${key}: takes a single date` };
    }
    if (filters[key]) {
      return { ok: false, code: 'single_value_key', message: `${key}: may appear only once` };
    }
    const resolved = resolveDate(key, parsed.values[0] ?? '', now, timeZone);
    if (!resolved.ok) return resolved;
    return { ok: true, key, negated, values: [resolved.bound.value], bound: resolved.bound };
  }

  const enumeration = enumerationFor(key);
  if (enumeration) {
    const values = parsed.values.map(v => v.toLowerCase());
    const invalid = values.find(v => !enumeration.includes(v));
    if (invalid !== undefined) {
      return {
        ok: false,
        code: 'invalid_value',
        message: `"${invalid}" is not a valid ${key}; expected ${enumeration.join(' or ')}`,
      };
    }
    return { ok: true, key, negated, values };
  }
  const values = key === 'provider' ? parsed.values.map(v => v.toLowerCase()) : parsed.values;
  return { ok: true, key, negated, values };
}

/** Records an accepted filter term in the structured filters. */
function applyFilter(filters: HistoryFilters, result: Extract<FilterResult, { ok: true }>): void {
  const { key, values } = result;
  switch (key) {
    case 'after':
    case 'before':
      // parseFilterTerm always sets a bound for a date key it accepts.
      if (result.bound) filters[key] = result.bound;
      return;
    case 'provider':
      addDistinct(result.negated ? filters.notProvider : filters.provider, values, false);
      return;
    case 'account':
    case 'profile':
      addDistinct(filters[key], values, true);
      return;
    case 'kind':
      addDistinct(filters.kind, values, false);
      return;
    case 'origin':
      addDistinct(filters.origin, values, false);
      return;
    case 'has':
      addDistinct(filters.has, values, false);
      return;
    case 'model':
      addDistinct(filters.model, values, false);
      return;
  }
}

function defaultTimeZone(): string {
  return Intl.DateTimeFormat().resolvedOptions().timeZone;
}

/**
 * Parses history-search query text.
 *
 * Never throws for user input: every term is either a filter, free text, or
 * an invalid term with an error. Invalid terms are excluded from both
 * `filters` and `freeText`, so a typo narrows nothing rather than returning
 * nothing. Throws `RangeError` only for an unknown `options.timeZone`.
 */
export function parseHistoryQuery(
  input: string,
  options: HistoryQueryParseOptions = {},
): ParsedHistoryQuery {
  const timeZone = options.timeZone ?? defaultTimeZone();
  const now = options.now ?? new Date();
  zoneFormatter(timeZone); // validate eagerly, even for queries without dates

  const filters = emptyHistoryFilters();
  const terms: HistoryQueryTerm[] = [];
  const errors: HistoryQueryError[] = [];
  const freeWords: string[] = [];

  for (const raw of splitTerms(input)) {
    const match = FILTER_TERM.exec(raw.text);
    if (!match) {
      terms.push({ type: 'text', ...raw });
      freeWords.push(raw.text);
      continue;
    }
    const result = parseFilterTerm(match, raw.text, filters, now, timeZone);
    if (result.ok) {
      applyFilter(filters, result);
      terms.push({
        type: 'filter',
        ...raw,
        key: result.key,
        negated: result.negated,
        values: result.values,
      });
    } else {
      const error: HistoryQueryError = {
        start: raw.start,
        end: raw.end,
        code: result.code,
        message: result.message,
      };
      errors.push(error);
      terms.push({ type: 'invalid', ...raw, error });
    }
  }

  return { filters, freeText: freeWords.join(' '), terms, errors };
}

// =============================================================================
// Serializer
// =============================================================================

/** Characters that force a value into quotes. */
const NEEDS_QUOTES = /[\s,"\\]/;

/**
 * Formats one filter value as query text: verbatim, or double-quoted with
 * `\"` and `\\` escapes when it is empty or contains whitespace, a comma, a
 * quote or a backslash. Completion and the advanced-search panel insert
 * values through this, so what they write parses back to the same value.
 */
export function formatHistoryQueryValue(value: string): string {
  if (value !== '' && !NEEDS_QUOTES.test(value)) return value;
  return `"${value.replace(/[\\"]/g, ch => `\\${ch}`)}"`;
}

function formatTerm(key: string, values: readonly string[], negated = false): string {
  return `${negated ? '-' : ''}${key}:${values.map(formatHistoryQueryValue).join(',')}`;
}

/**
 * Serializes filters to canonical query text: one term per key, in the
 * order of {@link HISTORY_QUERY_KEYS} (`-provider:` right after
 * `provider:`), values comma-joined and quoted when they contain
 * whitespace, a comma, a quote or a backslash, followed by the free text.
 *
 * The free text goes last and verbatim, so re-parsing the result yields the
 * same filters and free text. Clearing the panel is
 * `serializeHistoryFilters(emptyHistoryFilters(), parsed.freeText)`.
 */
export function serializeHistoryFilters(filters: HistoryFilters, freeText = ''): string {
  const parts: string[] = [];
  const list = (key: string, values: readonly string[], negated = false) => {
    if (values.length > 0) parts.push(formatTerm(key, values, negated));
  };
  list('kind', filters.kind);
  list('provider', filters.provider);
  list('provider', filters.notProvider, true);
  list('account', filters.account);
  list('profile', filters.profile);
  list('origin', filters.origin);
  list('model', filters.model);
  if (filters.after) list('after', [filters.after.value]);
  if (filters.before) list('before', [filters.before.value]);
  list('has', filters.has);
  const text = freeText.trim();
  if (text !== '') parts.push(text);
  return parts.join(' ');
}

// =============================================================================
// REST mapping
// =============================================================================

/** REST spelling of each `origin:` value (the `origin_kind` column). */
const ORIGIN_REST_VALUE: Record<HistoryOriginValue, string> = {
  human: 'human',
  ask: 'agent_ask',
};

export interface HistoryRestParamsOptions {
  /** Forwarded as `limit` when given. */
  limit?: number;
}

/**
 * Maps a parsed query to the parameters of
 * `GET /api/v1/chat-history/sessions`: `q`, `kind`, `provider`,
 * `not_provider`, `account`, `profile`, `origin`, `model`, `after`,
 * `before`, `has` and `limit`. Alternatives are comma-joined; dates are the
 * resolved RFC 3339 instants. Parameters without a value are omitted, so
 * the result passes directly to `new URLSearchParams(...)`.
 */
export function historyQueryToRestParams(
  query: Pick<ParsedHistoryQuery, 'filters' | 'freeText'>,
  options: HistoryRestParamsOptions = {},
): Record<string, string> {
  const { filters } = query;
  const params: Record<string, string> = {};
  const set = (name: string, values: readonly string[]) => {
    if (values.length > 0) params[name] = values.join(',');
  };
  const q = query.freeText.trim();
  if (q !== '') params['q'] = q;
  set('kind', filters.kind);
  set('provider', filters.provider);
  set('not_provider', filters.notProvider);
  set('account', filters.account);
  set('profile', filters.profile);
  set(
    'origin',
    filters.origin.map(o => ORIGIN_REST_VALUE[o]),
  );
  set('model', filters.model);
  if (filters.after) params['after'] = filters.after.instant;
  if (filters.before) params['before'] = filters.before.instant;
  set('has', filters.has);
  if (options.limit !== undefined) params['limit'] = String(options.limit);
  return params;
}
