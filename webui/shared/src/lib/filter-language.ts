// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The filter language shared by the sidebars' search boxes: the left
 * sidebar's history search (`history-query.ts`) and the right sidebar's
 * changes filter (`changes-query` in the app). One tokenizer, one value
 * syntax, one desugaring of the shortcuts, and one generic parser and
 * completion over a {@link FilterLanguageSpec}
 * (specs/Encrypted-Chat-History-Database.md, "Filter language and advanced
 * search in the history sidebar", amended 2026-11-19):
 *
 * - `key:value` filters, comma alternatives, double quotes, free text;
 * - sigil shortcuts, each standing for the key a sidebar maps it to: `#`
 *   (a branch or plan), `@` (an agent, person or account), `!` (a priority or
 *   status); `#manager-ux` is `branch:manager-ux` where `#` means `branch`;
 * - `-` before any term negates it (`-#ux-home`, `-status:done`), where the
 *   sidebar's key allows it;
 * - the operator's `?` rule: `?` at the start of a term opens the menu of
 *   keys; `?key:value` is an alias of `key:value`; a lone `?` (or `?ke`, a key
 *   still being chosen) is not a search term.
 *
 * Canonical form: a sigil or `?` term written as `key:value`
 * ({@link canonicalFilterQuery}); chips and the box show it once the box
 * loses focus, and the page URL's `?q=` holds the box's text.
 */

import { format, t } from '../l10n';

/** A span of the input, in UTF-16 code units. */
export interface FilterQuerySpan {
  start: number;
  end: number;
}

/** Machine-readable error categories, one per rule a term can break. */
export type FilterQueryErrorCode =
  /** `key:` names no key of the language. */
  | 'unknown_key'
  /** A value is not accepted by its key (enumeration, date, comma, stray quote). */
  | 'invalid_value'
  /** `key:` with nothing after it, or an empty comma alternative. */
  | 'missing_value'
  /** A quoted value is not closed before the end of the query. */
  | 'unterminated_quote'
  /** A leading `-` on a key that cannot be negated. */
  | 'negation_unsupported'
  /** A comma list, or a repetition, of a single-valued key. */
  | 'single_value_key'
  /**
   * A regular-expression construct in a text term (the session search,
   * specs/Hub-Synced-Session-Search.md: the language has none).
   */
  | 'regex_unsupported'
  /** A `prefix*` of fewer than three letters or digits (the session search). */
  | 'prefix_too_short'
  /**
   * An exclusion (`-word`) in a query with no term that selects: no positive
   * text term, scope or filter (the session search).
   */
  | 'exclusion_only';

// =============================================================================
// Tokenizer
// =============================================================================

const WHITESPACE = /\s/;

/** One whitespace-separated term of the input, with its span. */
export interface RawTerm extends FilterQuerySpan {
  text: string;
}

/**
 * Splits the input into terms at whitespace outside double quotes. Inside
 * quotes a backslash escapes the next character, so `\"` does not close the
 * quote. A quote left open extends its term to the last non-whitespace
 * character of the input.
 */
export function splitTerms(input: string): RawTerm[] {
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

// =============================================================================
// Sigils, `?` and negation
// =============================================================================

/** The sigil shortcuts. */
export const FILTER_SIGILS = ['#', '@', '!'] as const;
export type FilterSigil = (typeof FILTER_SIGILS)[number];

/**
 * What each sigil means in general; a sidebar maps it to one of its keys.
 * Getters, read in the current locale.
 */
export const FILTER_SIGIL_MEANING: Record<FilterSigil, string> = {
  get '#'() {
    return format(t`a branch or plan`);
  },
  get '@'() {
    return format(t`an agent, person or account`);
  },
  get '!'() {
    return format(t`a priority or status`);
  },
};

/**
 * `Unknown filter key "foo"`: the error of a `key:` the language does not
 * have (every filter language's one wording).
 */
export function unknownFilterKeyMessage(key: string): string {
  return format(t({ comment: 'key: the key as typed' })`Unknown filter key "${key}"`);
}

/** `-branch: is not supported`: the error of a `-` before a key that cannot be negated. */
export function negationUnsupportedMessage(key: string): string {
  return format(t({ comment: 'key: a filter key, kept as it is' })`-${key}: is not supported`);
}

/** A term as the parser reads it, after the shortcuts. */
export type DesugaredTerm =
  /** A lone `?`, or `?` and the start of a key: a key being chosen, no search term. */
  | { kind: 'pending'; negated: boolean; keyPrefix: string }
  | {
      kind: 'term';
      /** The term as `key:value` (or the term itself when it is no shortcut). */
      text: string;
      /** How many characters of the typed term stand for `prefix` (`-#`, `?key:`). */
      typedPrefixLength: number;
      /** The canonical key part (`-branch:`); '' for a term that is no shortcut. */
      prefix: string;
      sigil?: FilterSigil;
      /** Typed as `?key:`. */
      alias?: boolean;
    };

const KEY_NAME = /^[A-Za-z][A-Za-z0-9_]*$/;
const ALIAS = /^(-?)\?([A-Za-z][A-Za-z0-9_]*):/;

/**
 * Reads the shortcuts of one typed term: `?`, `?key:`, a sigil the sidebar
 * maps (`sigils`), and the `-` before any of them. Anything else is the term
 * itself.
 */
export function desugarFilterTerm(
  text: string,
  sigils: Partial<Record<FilterSigil, string>>,
): DesugaredTerm {
  const negated = text.startsWith('-');
  const body = negated ? text.slice(1) : text;
  if (body.startsWith('?')) {
    const alias = ALIAS.exec(text);
    if (alias) {
      const prefix = `${alias[1]}${alias[2]}:`;
      return {
        kind: 'term',
        text: prefix + text.slice(alias[0].length),
        typedPrefixLength: alias[0].length,
        prefix,
        alias: true,
      };
    }
    const keyPrefix = body.slice(1);
    if (keyPrefix === '' || KEY_NAME.test(keyPrefix)) {
      return { kind: 'pending', negated, keyPrefix };
    }
    return { kind: 'term', text, typedPrefixLength: 0, prefix: '' };
  }
  const sigil = body.charAt(0) as FilterSigil;
  const key = (FILTER_SIGILS as readonly string[]).includes(sigil) ? sigils[sigil] : undefined;
  if (key) {
    const prefix = `${negated ? '-' : ''}${key}:`;
    const typedPrefixLength = (negated ? 1 : 0) + 1;
    return {
      kind: 'term',
      text: prefix + text.slice(typedPrefixLength),
      typedPrefixLength,
      prefix,
      sigil,
    };
  }
  return { kind: 'term', text, typedPrefixLength: 0, prefix: '' };
}

// =============================================================================
// The generic parser
// =============================================================================

/** A sidebar's language: its keys, what its sigils stand for, what may be negated. */
export interface FilterLanguageSpec {
  /** The keys, in canonical order. */
  keys: readonly string[];
  /** The key each sigil stands for; a sigil absent here is free text. */
  sigils: Partial<Record<FilterSigil, string>>;
  /** Whether `-` may negate `key`; default: every key. */
  negatable?: (key: string) => boolean;
  /** One line about each key (the `?` menu). */
  describe?: Readonly<Record<string, string>>;
  /** The values each key accepts, when it is an enumeration (lower case). */
  enumerations?: Readonly<Record<string, readonly string[]>>;
  /**
   * The keys whose value is a numeric comparison, by unit: `prompt:>100k`,
   * `dur:>10s`, `cost:>0.05`, `size:<2mb` ({@link parseNumericComparison}).
   */
  numeric?: Readonly<Record<string, NumericUnit>>;
}

// =============================================================================
// Numeric comparisons (an extension of the language, 2026-11-19: the LLM
// view's `prompt:`, `dur:`, `cost:` and `size:` keys)
// =============================================================================

/** What a numeric key counts: tokens, milliseconds, US dollars or bytes. */
export type NumericUnit = 'count' | 'duration' | 'usd' | 'bytes';

export type NumericOperator = '>' | '>=' | '<' | '<=' | '=';

/** A numeric key's value: an operator and a number in the key's base unit. */
export interface NumericComparison {
  op: NumericOperator;
  /** Tokens, milliseconds, dollars or bytes. */
  value: number;
}

const SUFFIXES: Record<NumericUnit, Record<string, number>> = {
  count: { '': 1, k: 1e3, m: 1e6 },
  duration: { '': 1, ms: 1, s: 1000, m: 60_000, min: 60_000, h: 3_600_000 },
  usd: { '': 1 },
  bytes: {
    '': 1,
    b: 1,
    k: 1024,
    kb: 1024,
    m: 1024 ** 2,
    mb: 1024 ** 2,
    g: 1024 ** 3,
    gb: 1024 ** 3,
  },
};

const NUMERIC_VALUE = /^(>=|<=|>|<|=)?\$?(\d+(?:\.\d+)?|\.\d+)([a-z]*)$/i;

/**
 * Parses a numeric key's value: an optional operator (`>`, `>=`, `<`, `<=`,
 * `=`; none is `>=`, "at least"), a number, and a unit suffix of the key's
 * kind (`100k` tokens; `10s`, `250ms`, `2m` of time, a bare number being
 * milliseconds; `$0.05` or `0.05` dollars; `2mb` of size).
 */
export function parseNumericComparison(
  key: string,
  text: string,
  unit: NumericUnit,
): { ok: true; comparison: NumericComparison } | ({ ok: false } & TermFailure) {
  const match = NUMERIC_VALUE.exec(text.trim());
  const scale = match ? SUFFIXES[unit][(match[3] ?? '').toLowerCase()] : undefined;
  if (!match || scale === undefined) {
    const example = { count: '>100k', duration: '>10s', usd: '>0.05', bytes: '>1mb' }[unit];
    return {
      ok: false,
      code: 'invalid_value',
      message: `${key}: takes a comparison such as ${key}:${example}`,
    };
  }
  return {
    ok: true,
    comparison: { op: (match[1] as NumericOperator) || '>=', value: Number(match[2]) * scale },
  };
}

/** Whether `actual` satisfies the comparison (an unknown value never does). */
export function compareNumeric(comparison: NumericComparison, actual: number | undefined): boolean {
  if (actual === undefined || Number.isNaN(actual)) return false;
  switch (comparison.op) {
    case '>':
      return actual > comparison.value;
    case '>=':
      return actual >= comparison.value;
    case '<':
      return actual < comparison.value;
    case '<=':
      return actual <= comparison.value;
    default:
      return actual === comparison.value;
  }
}

export interface FilterTextTerm extends FilterQuerySpan {
  type: 'text';
  text: string;
}
export interface FilterFilterTerm<K extends string = string> extends FilterQuerySpan {
  type: 'filter';
  /** As typed. */
  text: string;
  key: K;
  negated: boolean;
  values: string[];
  /** The term in canonical form (`branch:manager-ux` for `#manager-ux`). */
  canonical: string;
  /** The shortcut it was typed with, if any. */
  sigil?: FilterSigil;
  /** A numeric key's comparison. */
  comparison?: NumericComparison;
}
export interface FilterInvalidTerm extends FilterQuerySpan {
  type: 'invalid';
  text: string;
  error: FilterQueryError;
}
/** A `?` still choosing a key: no search term, no error. */
export interface FilterPendingTerm extends FilterQuerySpan {
  type: 'pending';
  text: string;
}
export interface FilterQueryError extends FilterQuerySpan {
  code: FilterQueryErrorCode;
  message: string;
}
export type FilterQueryTerm<K extends string = string> =
  | FilterTextTerm
  | FilterFilterTerm<K>
  | FilterInvalidTerm
  | FilterPendingTerm;

/** One accepted filter: its key, whether negated, its alternatives. */
export interface FilterClause {
  key: string;
  negated: boolean;
  values: string[];
  /** A numeric key's comparison (its `values` hold the text as typed). */
  comparison?: NumericComparison;
}

export interface ParsedFilterQuery {
  terms: FilterQueryTerm[];
  /** The accepted filters, in order. */
  clauses: FilterClause[];
  /** The free-text words, joined by single spaces. */
  freeText: string;
  errors: FilterQueryError[];
}

/** A typed filter term: a `-`, a key, then `:`. */
export const FILTER_TERM = /^(-?)([A-Za-z][A-Za-z0-9_]*):/;

/** Parses a query of `spec`'s language. Never throws for user input. */
export function parseFilterQuery(input: string, spec: FilterLanguageSpec): ParsedFilterQuery {
  const terms: FilterQueryTerm[] = [];
  const clauses: FilterClause[] = [];
  const errors: FilterQueryError[] = [];
  const words: string[] = [];
  const invalid = (raw: RawTerm, failure: TermFailure) => {
    const error = { start: raw.start, end: raw.end, code: failure.code, message: failure.message };
    errors.push(error);
    terms.push({ type: 'invalid', ...raw, error });
  };
  for (const raw of splitTerms(input)) {
    const term = desugarFilterTerm(raw.text, spec.sigils);
    if (term.kind === 'pending') {
      terms.push({ type: 'pending', ...raw });
      continue;
    }
    const match = FILTER_TERM.exec(term.text);
    if (!match) {
      terms.push({ type: 'text', ...raw });
      words.push(raw.text);
      continue;
    }
    const negated = match[1] === '-';
    const key = (match[2] ?? '').toLowerCase();
    if (!spec.keys.includes(key)) {
      invalid(raw, { code: 'unknown_key', message: unknownFilterKeyMessage(match[2] ?? '') });
      continue;
    }
    if (negated && spec.negatable && !spec.negatable(key)) {
      invalid(raw, {
        code: 'negation_unsupported',
        message: negationUnsupportedMessage(key),
      });
      continue;
    }
    const valueText = term.text.slice(match[0].length);
    if (valueText === '') {
      invalid(raw, { code: 'missing_value', message: `${key}: needs a value` });
      continue;
    }
    const unit = spec.numeric?.[key];
    if (unit) {
      const numeric = parseNumericComparison(key, valueText, unit);
      if (!numeric.ok) {
        invalid(raw, numeric);
        continue;
      }
      clauses.push({ key, negated, values: [valueText], comparison: numeric.comparison });
      terms.push({
        type: 'filter',
        ...raw,
        key,
        negated,
        values: [valueText],
        canonical: `${negated ? '-' : ''}${key}:${valueText}`,
        comparison: numeric.comparison,
      });
      continue;
    }
    const parsed = parseValues(key, valueText);
    if (!parsed.ok) {
      invalid(raw, parsed);
      continue;
    }
    const enumeration = spec.enumerations?.[key];
    const values = enumeration ? parsed.values.map(v => v.toLowerCase()) : parsed.values;
    const unknown = enumeration ? values.find(v => !enumeration.includes(v)) : undefined;
    if (unknown !== undefined) {
      invalid(raw, {
        code: 'invalid_value',
        message: `"${unknown}" is not a valid ${key}; expected ${enumeration!.join(', ')}`,
      });
      continue;
    }
    clauses.push({ key, negated, values });
    terms.push({
      type: 'filter',
      ...raw,
      key,
      negated,
      values,
      canonical: `${negated ? '-' : ''}${key}:${valueText}`,
      ...(term.kind === 'term' && term.sigil ? { sigil: term.sigil } : {}),
    });
  }
  return { terms, clauses, freeText: words.join(' '), errors };
}

/**
 * The query in canonical form: every filter term as `key:value` (a sigil or
 * `?key:` written out), a lone `?` dropped, everything else as typed.
 */
export function canonicalFilterQuery(input: string, terms: readonly FilterQueryTerm[]): string {
  let out = '';
  let at = 0;
  for (const term of terms) {
    out += input.slice(at, term.start);
    if (term.type === 'filter') out += term.canonical;
    else if (term.type !== 'pending') out += input.slice(term.start, term.end);
    at = term.end;
  }
  out += input.slice(at);
  const changed = terms.some(
    term => term.type === 'pending' || (term.type === 'filter' && term.canonical !== term.text),
  );
  return changed ? out.replace(/ {2,}/g, ' ').trim() : input;
}

export type TermFailure = {
  code: FilterQueryErrorCode;
  message: string;
  /** For `unterminated_quote`: the offset of the unclosed quote in the value text. */
  offset?: number;
};
export type ValuesResult = { ok: true; values: string[] } | ({ ok: false } & TermFailure);

/**
 * Parses the value part of a filter term (after `key:`) into its comma
 * alternatives. An alternative is a run of characters other than `,` and `"`,
 * or a double-quoted string with `\"` and `\\` escapes.
 *
 * A comma inside a value is rejected rather than accepted: the REST API
 * receives alternatives comma-joined, so a value containing one could not be
 * transmitted unambiguously (recorded in the spec).
 */
export function parseValues(key: string, text: string): ValuesResult {
  const values: string[] = [];
  const length = text.length;
  let i = 0;
  for (;;) {
    let value = '';
    if (text.charAt(i) === '"') {
      const open = i;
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
        return {
          ok: false,
          code: 'unterminated_quote',
          message: format(
            t({ comment: 'key: a filter key, kept as it is' })`Unclosed quote in ${key}:`,
          ),
          offset: open,
        };
      }
      if (i < length && text.charAt(i) !== ',') {
        return {
          ok: false,
          code: 'invalid_value',
          message: format(
            t({
              comment: 'key: a filter key, kept as it is',
            })`Unexpected text after the closing quote in ${key}:`,
          ),
        };
      }
      if (value.includes(',')) {
        return {
          ok: false,
          code: 'invalid_value',
          message: format(
            t({
              comment: 'key: a filter key, kept as it is',
            })`A ${key} value cannot contain a comma`,
          ),
        };
      }
    } else {
      while (i < length && text.charAt(i) !== ',') {
        const ch = text.charAt(i);
        if (ch === '"') {
          return {
            ok: false,
            code: 'invalid_value',
            message: format(
              t({
                comment: 'key: a filter key, kept as it is',
              })`Quote a ${key} value as a whole: ${key}:"…"`,
            ),
          };
        }
        value += ch;
        i++;
      }
    }
    if (value.trim() === '') {
      return {
        ok: false,
        code: 'missing_value',
        message: format(t({ comment: 'key: a filter key, kept as it is' })`Empty ${key} value`),
      };
    }
    values.push(value);
    if (i >= length) return { ok: true, values };
    // text.charAt(i) is a comma: another alternative follows.
    i++;
    if (i >= length) {
      return {
        ok: false,
        code: 'missing_value',
        message: format(
          t({ comment: 'key: a filter key, kept as it is' })`Empty ${key} value after the comma`,
        ),
      };
    }
  }
}

/**
 * `input` with `key`'s terms replaced by one `key:` term of `values` (none:
 * removed), the other terms as typed: what an advanced panel's control writes.
 */
export function replaceFilterKey(
  input: string,
  spec: FilterLanguageSpec,
  key: string,
  values: readonly string[],
): string {
  const { terms } = parseFilterQuery(input, spec);
  const kept = terms
    .filter(entry => !(entry.type === 'filter' && entry.key === key && !entry.negated))
    .map(entry => input.slice(entry.start, entry.end));
  const quote = (v: string) =>
    v !== '' && !/[\s,"\\]/.test(v) ? v : `"${v.replace(/[\\"]/g, ch => `\\${ch}`)}"`;
  const term = values.length > 0 ? `${key}:${values.map(quote).join(',')}` : '';
  return [term, ...kept].filter(Boolean).join(' ');
}
