// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The session-search query language, as the WebUI reads it for completion
 * and underlining (specs/Hub-Synced-Session-Search.md, "The session-search
 * query language (HSS2)").
 *
 * The language is the shared filter language (`filter-language.ts`: the
 * tokenizer, the value syntax, the sigils, `-` negation, the `?` key menu and
 * the `?key:` alias) over the keys of `session-search-catalogue.json`, plus:
 *
 * - **scope keys** (`title:`, `session:`, `content:`, `issue:`,
 *   `milestone:`), valid alone or followed by one text term;
 * - **text terms**: words, `"phrases"` and `prefix*` (at least three letters
 *   or digits), the operators the FTS5 store runs; `OR`, `NOT` and
 *   parentheses are literal words;
 * - **exclusions**: `-` before a text term (`-draft`, `-"a phrase"`,
 *   `-prefix*`, `-https://…`) drops every session the term matches
 *   anywhere; a query of exclusions alone is `exclusion_only`;
 * - **regular expressions rejected** with the construct and its position.
 *
 * The hub's parser (`crates/ah-search-query`) is authoritative: the box sends
 * the query text and the hub answers with the same errors. Both read the same
 * catalogue file, and both run the conformance fixtures
 * `crates/ah-search-query/tests/fixtures/session_query_conformance.json`, so
 * the two readings cannot drift apart unnoticed.
 *
 * Spans and positions are UTF-16 code-unit offsets (the DOM's); the hub and
 * the CLI count the same positions in Unicode scalar values.
 */

import { format, t, tn } from '../l10n';
import catalogueJson from './session-search-catalogue.json';
import {
  FILTER_TERM,
  desugarFilterTerm,
  negationUnsupportedMessage,
  parseValues,
  splitTerms,
  type FilterQueryErrorCode,
  type RawTerm,
  type FilterQuerySpan,
  type FilterSigil,
} from './filter-language.js';
import {
  computeFilterCompletions,
  sharedFilterHelp,
  type Candidate,
  type FilterCompletionLanguage,
  type HistoryCompletionResult,
} from './history-completion.js';
import {
  dateSyntaxMessage,
  formatHistoryQueryValue,
  needsValueMessage,
  singleDateMessage,
} from './history-query.js';

// =============================================================================
// The catalogue
// =============================================================================

/** What a key's value is (the Rust crate's `ValueKind`). */
export type SessionSearchValueKind =
  | 'scope'
  | 'name'
  | 'substring'
  | 'prefix'
  | 'enumeration'
  | 'date'
  | 'pullRequest';

/** One key of the session-search language. */
export interface SessionSearchKeySpec {
  key: string;
  sigil?: string;
  description: string;
  value: SessionSearchValueKind;
  values?: readonly { value: string; description: string }[];
  lowercase?: boolean;
  bound?: 'lower' | 'upper';
  items: 'sessions' | 'issues' | 'milestones' | 'all';
  negatable: boolean;
}

export interface SessionSearchCatalogue {
  regexKeys: readonly string[];
  keys: readonly SessionSearchKeySpec[];
}

/** The catalogue, in `?` menu order: scope keys first (HSS-AREQ8). */
export const SESSION_SEARCH_CATALOGUE: SessionSearchCatalogue =
  catalogueJson as SessionSearchCatalogue;

/** The keys, in `?` menu order. */
export const SESSION_SEARCH_KEYS: readonly string[] = SESSION_SEARCH_CATALOGUE.keys.map(k => k.key);

/** The scope keys, in menu order. */
export const SESSION_SEARCH_SCOPE_KEYS: readonly string[] = SESSION_SEARCH_CATALOGUE.keys
  .filter(k => k.value === 'scope')
  .map(k => k.key);

/** The sigils of the session search box (`@` agent, `#` branch). */
export const SESSION_SEARCH_SIGILS: Partial<Record<FilterSigil, string>> = Object.fromEntries(
  SESSION_SEARCH_CATALOGUE.keys.filter(k => k.sigil).map(k => [k.sigil, k.key]),
);

/** The key spec of `key` (lower case). */
export function sessionSearchKey(key: string): SessionSearchKeySpec | undefined {
  return SESSION_SEARCH_CATALOGUE.keys.find(k => k.key === key);
}

/**
 * A key's description in the current locale. The catalogue's `description`
 * is the English source (the hub and the CLI read it too); each known key's
 * is a message of the same text, and a key the messages do not know yet
 * shows the catalogue's. `undefined` for a key the catalogue does not have.
 */
export function sessionSearchKeyDescription(key: string): string | undefined {
  switch (key) {
    case 'title':
      return format(t`Search session titles`);
    case 'session':
      return format(t`Search session handles and ids`);
    case 'content':
      return format(t`Search session contents`);
    case 'issue':
      return format(t`Search issues`);
    case 'milestone':
      return format(t`Search milestones`);
    case 'agent':
      return format(t`Agent that ran the session (@)`);
    case 'host':
      return format(t`Host the session ran on`);
    case 'repo':
      return format(t`Repository name or remote`);
    case 'branch':
      return format(t`Branch (#)`);
    case 'cwd':
      return format(t`Working directory prefix`);
    case 'model':
      return sharedFilterHelp('model');
    case 'tool':
      return format(t`Tool the agent called`);
    case 'file':
      return format(t`File the session read or changed`);
    case 'url':
      return format(t`URL the session fetched or cited`);
    case 'pr':
      return format(t`Pull request: 123, owner/repo#123 or its URL`);
    case 'role':
      return format(t`Text matches only in turns of this role`);
    case 'source':
      return format(t`Where the session comes from`);
    case 'has':
      return format(
        t`Sessions carrying citations, attachments, a PR, a file, a tool call or a URL`,
      );
    case 'after':
      return sharedFilterHelp('after');
    case 'before':
      return sharedFilterHelp('before');
    case 'since':
      return format(t`Updated since: 7d, 4w, 6m, 1y or a date`);
    case 'kind':
      return sharedFilterHelp('kind');
    case 'provider':
      return format(t`Chat service or coding agent`);
    case 'account':
      return sharedFilterHelp('account');
    case 'profile':
      return sharedFilterHelp('profile');
    case 'origin':
      return sharedFilterHelp('origin');
    case 'sort':
      return format(t`Order other than the default ranking: recent`);
    default:
      return sessionSearchKey(key)?.description;
  }
}

/**
 * An enumerated value's description in the current locale (`role:user` →
 * "Turns a person wrote"), as {@link sessionSearchKeyDescription} reads the
 * catalogue's.
 */
export function sessionSearchValueDescription(key: string, value: string): string | undefined {
  switch (`${key}:${value}`) {
    case 'role:user':
      return format(t`Turns a person wrote`);
    case 'role:assistant':
      return format(t`The agent's replies`);
    case 'role:tool':
      return format(t`Tool calls and results`);
    case 'role:system':
      return format(t`System messages`);
    case 'source:native':
      return format(t`Recorded by Agent Harbor`);
    case 'source:imported':
      return format(t`Imported from an agent's own files`);
    case 'source:chat':
      return format(t`A chat synced from a chat service`);
    case 'source:browser':
      return format(t`A chat made by browser automation`);
    case 'has:citations':
      return sharedFilterHelp('has:citations');
    case 'has:attachments':
      return sharedFilterHelp('has:attachments');
    case 'has:pr':
      return format(t`Linked to a pull request`);
    case 'has:file':
      return format(t`Read or changed a file`);
    case 'has:tool':
      return format(t`Called a tool`);
    case 'has:url':
      return format(t`Fetched or cited a URL`);
    case 'kind:coding':
      return sharedFilterHelp('kind:coding');
    case 'kind:chat':
      return format(t({ ctx: 'session kind' })`Chats`);
    case 'origin:human':
      return sharedFilterHelp('origin:human');
    case 'origin:ask':
      return sharedFilterHelp('origin:ask');
    case 'sort:recent':
      return format(t`Most recently updated first`);
    default:
      return sessionSearchKey(key)?.values?.find(v => v.value === value)?.description;
  }
}

// =============================================================================
// Terms
// =============================================================================

/** The session search's error: the shared shape plus the operator and its position. */
export interface SessionSearchError extends FilterQuerySpan {
  code: FilterQueryErrorCode;
  message: string;
  /** The construct at fault, as typed (`foo:`, `.*`, `*`, `"`). */
  operator: string;
  /** Where the operator starts. */
  position: number;
}

/** How a text term matches. */
export type SessionSearchTextKind = 'word' | 'phrase' | 'prefix' | 'url';

export interface SessionSearchText {
  kind: SessionSearchTextKind;
  /** A word as typed, a phrase unquoted, a prefix without its stars. */
  text: string;
}

export type SessionSearchTerm =
  | (FilterQuerySpan & { type: 'pending'; text: string })
  | (FilterQuerySpan & { type: 'text'; text: string; term: SessionSearchText })
  /** `-` and a text term: the term matches as it would without the `-`, and drops its sessions. */
  | (FilterQuerySpan & { type: 'exclusion'; text: string; term: SessionSearchText })
  | (FilterQuerySpan & {
      type: 'scope';
      text: string;
      key: string;
      term?: SessionSearchText;
      canonical: string;
    })
  | (FilterQuerySpan & {
      type: 'filter';
      text: string;
      key: string;
      negated: boolean;
      values: string[];
      canonical: string;
    })
  | (FilterQuerySpan & { type: 'invalid'; text: string; error: SessionSearchError });

export interface ParsedSessionSearchQuery {
  terms: SessionSearchTerm[];
  errors: SessionSearchError[];
}

/** The shortest prefix of a `word*` term, in letters or digits. */
export const MIN_PREFIX_CHARS = 3;

/** Rust's `char::is_alphanumeric`. */
const ALPHANUMERIC = /[\p{Alphabetic}\p{N}]/u;

type TextResult =
  | { ok: true; term: SessionSearchText }
  | { ok: false; code: FilterQueryErrorCode; operator: string; offset: number; message: string };

/**
 * A URL-shaped term: a scheme (an ASCII letter, then ASCII letters, digits,
 * `+`, `.` or `-`; RFC 3986 §3.1, https://www.rfc-editor.org/rfc/rfc3986#section-3.1),
 * `://`, and at least one character, none a double quote. It is literal free
 * text, never a key, and not checked for regular expressions (Rust:
 * `ah_search_query::is_url_shaped`; the conformance fixtures keep the two equal).
 */
const URL_SHAPED = /^[A-Za-z][A-Za-z0-9+.-]*:\/\/[^"]+$/;

/** Whether `term` is URL-shaped (see {@link URL_SHAPED}). */
export function isUrlShaped(term: string): boolean {
  return URL_SHAPED.test(term);
}

/** The error of a regular-expression construct in a text term. */
function regexUnsupportedMessage(operator: string): string {
  return format(
    t({
      comment: 'operator: the regular-expression construct found, as typed (.*, [a-z])',
    })`Regular expressions are not supported (${operator}); quote the term to search for it as text`,
  );
}

/** "Quote a phrase as a whole: "…"". */
const quoteWholePhraseMessage = () => format(t`Quote a phrase as a whole: "…"`);

/** Reads one text term: a URL, a phrase, a word or a prefix; refuses regular expressions. */
export function classifySessionSearchText(term: string): TextResult {
  if (isUrlShaped(term)) return { ok: true, term: { kind: 'url', text: term } };
  if (term.startsWith('"')) return phrase(term);
  const regex = detectRegex(term);
  if (regex) {
    return {
      ok: false,
      code: 'regex_unsupported',
      operator: regex.operator,
      offset: regex.offset,
      message: regexUnsupportedMessage(regex.operator),
    };
  }
  const quote = term.indexOf('"');
  if (quote >= 0) {
    return {
      ok: false,
      code: 'invalid_value',
      operator: '"',
      offset: quote,
      message: quoteWholePhraseMessage(),
    };
  }
  if (term.endsWith('*')) {
    const stem = term.replace(/\*+$/, '');
    const letters = Array.from(stem).filter(c => ALPHANUMERIC.test(c)).length;
    if (letters >= MIN_PREFIX_CHARS) return { ok: true, term: { kind: 'prefix', text: stem } };
    if (letters > 0) {
      return {
        ok: false,
        code: 'prefix_too_short',
        operator: '*',
        offset: stem.length,
        message: prefixTooShortMessage(),
      };
    }
  }
  return { ok: true, term: { kind: 'word', text: term } };
}

/** The error of a prefix with too few letters before its `*`. */
function prefixTooShortMessage(): string {
  const count = MIN_PREFIX_CHARS;
  return format(
    tn(
      'A prefix search needs at least {$count} letter or digit before the *',
      'A prefix search needs at least {$count} letters or digits before the *',
      { count },
    ),
  );
}

function phrase(term: string): TextResult {
  let text = '';
  let close = -1;
  let i = 1;
  while (i < term.length) {
    const ch = term.charAt(i);
    if (ch === '\\') {
      text += i + 1 < term.length ? term.charAt(i + 1) : '\\';
      i += 2;
      continue;
    }
    if (ch === '"') {
      close = i;
      break;
    }
    text += ch;
    i++;
  }
  if (close >= 0 && close + 1 < term.length) {
    return {
      ok: false,
      code: 'invalid_value',
      operator: '"',
      offset: close,
      message: format(t`Unexpected text after the closing quote; quote a phrase as a whole`),
    };
  }
  if (text === '') {
    return {
      ok: false,
      code: 'missing_value',
      operator: '""',
      offset: 0,
      message: format(t`An empty phrase`),
    };
  }
  return { ok: true, term: { kind: 'phrase', text } };
}

const SLASH_FORM_METACHARS = /[.*+?()[\]{}|\\^$]/;

/** The code points of `text` with their UTF-16 offsets. */
function codePoints(text: string): { ch: string; offset: number }[] {
  const out: { ch: string; offset: number }[] = [];
  let offset = 0;
  for (const ch of text) {
    out.push({ ch, offset });
    offset += ch.length;
  }
  return out;
}

/**
 * The first regular-expression construct of an unquoted term and its
 * offset, as the spec's table lists them, left to right.
 */
export function detectRegex(term: string): { operator: string; offset: number } | null {
  if (term.startsWith('/')) {
    const rest = term.slice(1);
    const close = rest.lastIndexOf('/');
    if (close >= 0) {
      const inside = rest.slice(0, close);
      const flags = rest.slice(close + 1);
      if (inside !== '' && /^[gimsuy]*$/.test(flags) && SLASH_FORM_METACHARS.test(inside)) {
        return { operator: '/…/', offset: 0 };
      }
    }
  }
  const chars = codePoints(term);
  const offsetAt = (index: number) => chars[index]?.offset ?? term.length;
  for (let index = 0; index < chars.length; index++) {
    const { ch, offset } = chars[index]!;
    const next = chars[index + 1]?.ch;
    let operator: string | null = null;
    if (ch === '.' && (next === '*' || next === '+' || next === '?')) {
      operator = term.slice(offset, offsetAt(index + 2));
    } else if (ch === '\\' && next !== undefined && 'dwsbDWSB'.includes(next)) {
      operator = term.slice(offset, offsetAt(index + 2));
    } else if (ch === '[') {
      const close = characterClass(chars, index);
      if (close !== null) operator = term.slice(offset, offsetAt(close + 1));
    } else if (ch === '|') {
      operator = '|';
    } else if (ch === '(' && next === '?') {
      operator = '(?';
    } else if (ch === '^' && index === 0) {
      operator = '^';
    } else if (ch === '$' && index > 0 && index + 1 === chars.length) {
      operator = '$';
    } else if (ch === '{' && index > 0) {
      const close = quantifier(chars, index);
      if (close !== null) operator = term.slice(offset, offsetAt(close + 1));
    }
    if (operator !== null) return { operator, offset };
  }
  return null;
}

function characterClass(chars: readonly { ch: string }[], open: number): number | null {
  let close = -1;
  for (let i = open + 1; i < chars.length; i++) {
    if (chars[i]!.ch === ']') {
      close = i;
      break;
    }
  }
  if (close < 0) return null;
  const inside = chars.slice(open + 1, close).map(c => c.ch);
  const negated = inside[0] === '^';
  let range = false;
  for (let i = 0; i + 2 < inside.length; i++) {
    if (
      ALPHANUMERIC.test(inside[i]!) &&
      inside[i + 1] === '-' &&
      ALPHANUMERIC.test(inside[i + 2]!)
    ) {
      range = true;
    }
  }
  const after = chars[close + 1]?.ch;
  const quantified = after === '*' || after === '+' || after === '?' || after === '{';
  return inside.length > 0 && (negated || range || quantified) ? close : null;
}

function quantifier(chars: readonly { ch: string }[], open: number): number | null {
  let i = open + 1;
  const isDigit = (index: number) => /^[0-9]$/.test(chars[index]?.ch ?? '');
  const start = i;
  while (isDigit(i)) i++;
  if (i === start) return null;
  if (chars[i]?.ch === ',') {
    i++;
    while (isDigit(i)) i++;
  }
  return chars[i]?.ch === '}' ? i : null;
}

const ABSOLUTE_DATE = /^(\d{4})-(\d{2})-(\d{2})$/;
const RELATIVE_DATE = /^(\d{1,4})([dwmy])$/i;

/** A date value's canonical text, or null when it is not one (the Rust `DateValue::parse`). */
export function canonicalSessionSearchDate(text: string): string | null {
  const absolute = ABSOLUTE_DATE.exec(text);
  if (absolute) {
    const [year, month, day] = [Number(absolute[1]), Number(absolute[2]), Number(absolute[3])];
    const valid =
      year >= 1970 &&
      year <= 9999 &&
      month >= 1 &&
      month <= 12 &&
      day >= 1 &&
      day <= new Date(Date.UTC(year, month, 0)).getUTCDate();
    return valid ? text : null;
  }
  const relative = RELATIVE_DATE.exec(text);
  return relative ? `${Number(relative[1])}${(relative[2] ?? '').toLowerCase()}` : null;
}

/** Whether `text` names a pull request: `123`, `owner/repo#123` or its URL. */
export function isPullRequest(text: string): boolean {
  const number = (s: string) => /^[0-9]+$/.test(s);
  const name = (s: string) => /^[A-Za-z0-9_.-]+$/.test(s);
  if (number(text)) return true;
  const hash = text.indexOf('#');
  if (hash >= 0) {
    const repo = text.slice(0, hash);
    const slash = repo.indexOf('/');
    if (slash < 0) return false;
    return (
      name(repo.slice(0, slash)) && name(repo.slice(slash + 1)) && number(text.slice(hash + 1))
    );
  }
  const scheme = /^https?:\/\//.exec(text);
  if (!scheme) return false;
  let rest = text.slice(scheme[0].length);
  if (rest.endsWith('/')) rest = rest.slice(0, -1);
  const at = rest.lastIndexOf('/pull/');
  return !/\s/u.test(rest) && at > 0 && number(rest.slice(at + '/pull/'.length));
}

type CheckResult =
  | { ok: true; values: string[] }
  | { ok: false; code: FilterQueryErrorCode; message: string };

/** `"x" is not a valid role; expected user, assistant, tool, system`. */
function invalidEnumerationMessage(bad: string, key: string, expected: string): string {
  return format(
    t({
      comment:
        'bad: the value as typed; key: the filter key; expected: the accepted values, comma-separated',
    })`"${bad}" is not a valid ${key}; expected ${expected}`,
  );
}

function checkValues(
  spec: SessionSearchKeySpec,
  values: string[],
  bounds: { lower: boolean; upper: boolean },
): CheckResult {
  const key = spec.key;
  switch (spec.value) {
    case 'date': {
      if (values.length !== 1) {
        return { ok: false, code: 'single_value_key', message: singleDateMessage(key) };
      }
      const canonical = canonicalSessionSearchDate(values[0]!);
      if (canonical === null) {
        return {
          ok: false,
          code: 'invalid_value',
          message: dateSyntaxMessage(key),
        };
      }
      const which = spec.bound === 'upper' ? 'upper' : 'lower';
      if (bounds[which]) {
        return {
          ok: false,
          code: 'single_value_key',
          message:
            which === 'upper'
              ? format(t`A query has one before: bound`)
              : format(t`A query has one after: or since: bound`),
        };
      }
      bounds[which] = true;
      return { ok: true, values: [canonical] };
    }
    case 'enumeration': {
      const lowered = values.map(v => v.toLowerCase());
      const allowed = (spec.values ?? []).map(v => v.value);
      const bad = lowered.find(v => !allowed.includes(v));
      if (bad !== undefined) {
        return {
          ok: false,
          code: 'invalid_value',
          message: invalidEnumerationMessage(bad, key, allowed.join(', ')),
        };
      }
      return { ok: true, values: lowered };
    }
    case 'pullRequest': {
      const bad = values.find(v => !isPullRequest(v));
      if (bad !== undefined) {
        return {
          ok: false,
          code: 'invalid_value',
          message: format(
            t({
              comment: 'bad: the value as typed',
            })`"${bad}" is not a pull request: give 123, owner/repo#123 or its URL`,
          ),
        };
      }
      return { ok: true, values };
    }
    default:
      return { ok: true, values: spec.lowercase ? values.map(v => v.toLowerCase()) : values };
  }
}

/**
 * Parses a session-search query term by term. Never throws: a term that
 * breaks a rule is an `invalid` term with its error.
 */
export function parseSessionSearchQuery(input: string): ParsedSessionSearchQuery {
  const terms: SessionSearchTerm[] = [];
  const errors: SessionSearchError[] = [];
  const bounds = { lower: false, upper: false };
  for (const raw of splitTerms(input)) {
    const invalid = (
      code: FilterQueryErrorCode,
      operator: string,
      position: number,
      message: string,
    ) => {
      const error: SessionSearchError = {
        start: raw.start,
        end: raw.end,
        code,
        message,
        operator,
        position,
      };
      errors.push(error);
      terms.push({ type: 'invalid', ...raw, error });
    };
    // `-` and a URL is the URL's exclusion, not the key `-https:`.
    if (raw.text.startsWith('-') && isUrlShaped(raw.text.slice(1))) {
      const excluded = exclusion(raw, invalid);
      if (excluded) terms.push(excluded);
      continue;
    }
    // A URL is literal text before anything else reads it: its scheme is not a key.
    if (isUrlShaped(raw.text)) {
      terms.push({ type: 'text', ...raw, term: { kind: 'url', text: raw.text } });
      continue;
    }
    const sugar = desugarFilterTerm(raw.text, SESSION_SEARCH_SIGILS);
    if (sugar.kind === 'pending') {
      terms.push({ type: 'pending', ...raw });
      continue;
    }
    const match = FILTER_TERM.exec(sugar.text);
    if (!match) {
      // A leading `-` excludes the text term after it.
      if (raw.text.startsWith('-')) {
        const excluded = exclusion(raw, invalid);
        if (excluded) terms.push(excluded);
        continue;
      }
      const text = classifySessionSearchText(raw.text);
      if (text.ok) terms.push({ type: 'text', ...raw, term: text.term });
      else invalid(text.code, text.operator, raw.start + text.offset, text.message);
      continue;
    }
    const operator = match[0];
    const negated = match[1] === '-';
    const typedKey = match[2] ?? '';
    const key = typedKey.toLowerCase();
    const valueOffset = sugar.prefix === '' ? match[0].length : sugar.typedPrefixLength;
    const valueText = raw.text.slice(valueOffset);
    const valueStart = raw.start + valueOffset;
    const spec = sessionSearchKey(key);
    if (!spec) {
      if (SESSION_SEARCH_CATALOGUE.regexKeys.includes(key)) {
        invalid(
          'regex_unsupported',
          operator,
          raw.start,
          format(
            t({
              comment: 'operator: the regular-expression key as typed (regex:)',
            })`Regular expressions are not supported (${operator}); the language has none`,
          ),
        );
      } else {
        invalid(
          'unknown_key',
          operator,
          raw.start,
          format(
            t({
              comment: 'key: the key as typed',
            })`Unknown filter key "${typedKey}"; quote the term to search for it as text`,
          ),
        );
      }
      continue;
    }
    if (negated && !spec.negatable) {
      invalid('negation_unsupported', operator, raw.start, negationUnsupportedMessage(key));
      continue;
    }
    const canonical = `${negated ? '-' : ''}${key}:${valueText}`;
    if (spec.value === 'scope') {
      if (valueText === '') {
        terms.push({ type: 'scope', ...raw, key, canonical });
        continue;
      }
      // A scope's term cannot be excluded: an exclusion drops a session that
      // holds the term anywhere, so it is written outside the scope.
      if (valueText.startsWith('-')) {
        invalid(
          'negation_unsupported',
          '-',
          valueStart,
          format(
            t({
              comment: 'key: a scope key, kept as it is; -term is query syntax',
            })`${key}:-… is not supported: write -term outside the scope; it drops the sessions that hold the term anywhere`,
          ),
        );
        continue;
      }
      const text = classifySessionSearchText(valueText);
      if (text.ok) terms.push({ type: 'scope', ...raw, key, term: text.term, canonical });
      else invalid(text.code, text.operator, valueStart + text.offset, text.message);
      continue;
    }
    if (valueText === '') {
      invalid('missing_value', operator, raw.start, needsValueMessage(key));
      continue;
    }
    const parsed = parseValues(key, valueText);
    if (!parsed.ok) {
      if (parsed.code === 'unterminated_quote' && parsed.offset !== undefined) {
        invalid(parsed.code, '"', valueStart + parsed.offset, parsed.message);
      } else {
        invalid(parsed.code, operator, raw.start, parsed.message);
      }
      continue;
    }
    const checked = checkValues(spec, parsed.values, bounds);
    if (!checked.ok) {
      invalid(checked.code, operator, raw.start, checked.message);
      continue;
    }
    terms.push({ type: 'filter', ...raw, key, negated, values: checked.values, canonical });
  }
  return refuseExclusionsAlone(terms, errors);
}

type InvalidReporter = (
  code: FilterQueryErrorCode,
  operator: string,
  position: number,
  message: string,
) => void;

/**
 * An exclusion term: `raw` starts with `-`, and the rest is read as a free
 * text term. A bare `-` is `missing_value`; `--…` is `invalid_value`; the
 * rest's own errors keep their operator, at their position in the query
 * (Rust: `parse::exclusion`).
 */
function exclusion(raw: RawTerm, invalid: InvalidReporter): SessionSearchTerm | null {
  const rest = raw.text.slice(1);
  if (rest === '') {
    invalid(
      'missing_value',
      '-',
      raw.start,
      format(t`- needs a term to exclude: -word drops the sessions that hold the word`),
    );
    return null;
  }
  if (rest.startsWith('-')) {
    invalid(
      'invalid_value',
      '--',
      raw.start,
      format(t`One - excludes a term; quote text that starts with - to search for it`),
    );
    return null;
  }
  const text = classifySessionSearchText(rest);
  if (text.ok) return { type: 'exclusion', ...raw, term: text.term };
  invalid(text.code, text.operator, raw.start + 1 + text.offset, text.message);
  return null;
}

/** A text term as it is written (a phrase quoted, a prefix with its star), for messages. */
function displayText(term: SessionSearchText): string {
  if (term.kind === 'phrase') return `"${term.text}"`;
  if (term.kind === 'prefix') return `${term.text}*`;
  return term.text;
}

/**
 * An exclusion narrows what the rest of the query selects; it selects nothing
 * itself. When no valid term selects (no positive text, scope or filter),
 * every exclusion becomes an `exclusion_only` error at its `-` (Rust:
 * `parse::refuse_exclusions_alone`). The errors stay in the order of the terms.
 */
function refuseExclusionsAlone(
  terms: SessionSearchTerm[],
  errors: SessionSearchError[],
): ParsedSessionSearchQuery {
  const selects = terms.some(
    term => term.type === 'text' || term.type === 'scope' || term.type === 'filter',
  );
  if (selects || !terms.some(term => term.type === 'exclusion')) return { terms, errors };
  const refused = terms.map((term): SessionSearchTerm => {
    if (term.type !== 'exclusion') return term;
    const excluded = displayText(term.term);
    const error: SessionSearchError = {
      start: term.start,
      end: term.end,
      code: 'exclusion_only',
      message: format(
        t({
          comment: 'excluded: the excluded term as typed (draft, "a phrase")',
        })`-${excluded} only excludes; add a word to search for, a scope or a filter`,
      ),
      operator: '-',
      position: term.start,
    };
    return { type: 'invalid', start: term.start, end: term.end, text: term.text, error };
  });
  return {
    terms: refused,
    errors: refused.flatMap(term => (term.type === 'invalid' ? [term.error] : [])),
  };
}

/**
 * The query in canonical form: every scope and filter term as `key:value`
 * (a sigil or `?key:` written out), a pending `?` dropped, the rest as typed.
 */
export function canonicalSessionSearchQuery(input: string): string {
  const { terms } = parseSessionSearchQuery(input);
  let out = '';
  let at = 0;
  for (const term of terms) {
    out += input.slice(at, term.start);
    if (term.type === 'filter' || term.type === 'scope') out += term.canonical;
    else if (term.type !== 'pending') out += input.slice(term.start, term.end);
    at = term.end;
  }
  out += input.slice(at);
  const changed = terms.some(
    term =>
      term.type === 'pending' ||
      ((term.type === 'filter' || term.type === 'scope') && term.canonical !== term.text),
  );
  return changed ? out.replace(/ {2,}/g, ' ').trim() : input;
}

// =============================================================================
// Completion
// =============================================================================

/** The values the box offers per key (hosts, agents, repos the hub knows). */
export type SessionSearchValues = Partial<Record<string, Candidate[]>>;

/** Starting points offered for the date keys (their details in the current locale). */
const dateStartingPoints = (): Candidate[] => [
  { value: '7d', detail: sharedFilterHelp('date:7d') },
  { value: '30d', detail: sharedFilterHelp('date:30d') },
  { value: '1y', detail: sharedFilterHelp('date:1y') },
];

/**
 * The session search's completion language: the catalogue's keys in menu
 * order (scope keys first), its descriptions, its sigils, its enumerations
 * and date starting points, and `values` for the other keys.
 */
export function sessionSearchCompletionLanguage(
  values: SessionSearchValues = {},
): FilterCompletionLanguage {
  return {
    keys: SESSION_SEARCH_KEYS,
    describe: key => sessionSearchKeyDescription(key),
    sigils: SESSION_SEARCH_SIGILS,
    parse: parseSessionSearchQuery,
    negatable: key => sessionSearchKey(key)?.negatable ?? false,
    candidates: key => {
      const spec = sessionSearchKey(key);
      if (!spec) return [];
      if (spec.value === 'enumeration') {
        return (spec.values ?? []).map(v => {
          const detail = sessionSearchValueDescription(key, v.value) ?? v.description;
          return { value: v.value, detail };
        });
      }
      if (spec.value === 'date') return dateStartingPoints();
      return values[key] ?? [];
    },
    fixedOrder: key => {
      const kind = sessionSearchKey(key)?.value;
      return kind === 'enumeration' || kind === 'date';
    },
    canonical: canonicalSessionSearchQuery,
  };
}

/** The completions at `cursor` in a session-search query. */
export function computeSessionSearchCompletions(
  text: string,
  cursor: number,
  values: SessionSearchValues = {},
  limit = 8,
): HistoryCompletionResult {
  return computeFilterCompletions(text, cursor, sessionSearchCompletionLanguage(values), limit);
}

/** A value as the box writes it (quoted when it needs to be). */
export const formatSessionSearchValue = formatHistoryQueryValue;
