/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox search (specs/Inbox-Prioritization.md § Searching the inbox;
 * WINBOX-REQ4, AFB-REQ8): the grammar and matcher the `/inbox` page, the
 * bell's list and Next / Back use. It is the same function as the server's
 * (`crates/ah-rest-api-contract/src/inbox_search.rs`); both are proven to
 * agree by one table of cases both test suites read
 * (`crates/ah-rest-api-contract/tests/fixtures/inbox_search_cases.json`).
 *
 * - **Grammar.** Terms separated by whitespace ({@link isInboxWhitespace}):
 *   `tag:<value>`, `session:<value>` or a bare `<value>`. Double quotes hold
 *   whitespace inside a term and are not part of its value (an unterminated
 *   quote runs to the end). Inside quotes `\"` is a literal `"` and `\\` a
 *   literal `\`; any other backslash is itself. A prefix is read only from
 *   the term's unquoted head (`"tag:x"` is a bare `tag:x`) and compares
 *   ignoring ASCII case. A term whose value is empty is ignored; a query with
 *   no terms is no search. {@link quoteSearchValue} writes a value back so it
 *   parses as itself.
 * - **Matching.** In lower case. `tag:` equals a tag; `session:` is a
 *   whole-token part of a name of the originating session (the characters
 *   either side of it, where there are any, are outside `[A-Za-z0-9_-]`; the
 *   names are its id, title, label, handle and handle name, or for an item no
 *   session raised its task's id and title); a bare term is any part of a tag
 *   or of one of those names. Every term must match.
 */

import type { InboxItem } from '@agent-harbor/rest-client';

/** One term of a search, its value in lower case. */
export type InboxSearchTerm =
  | { kind: 'tag'; value: string }
  | { kind: 'session'; value: string }
  | { kind: 'any'; value: string };

/** What a search looks at in an item. */
export interface InboxSearchSubject {
  tags: readonly string[];
  names: readonly string[];
}

/** The subject of an inbox item (the names of its originating session and its tags). */
export function inboxSearchSubject(item: InboxItem): InboxSearchSubject {
  const names: string[] = [];
  if (item.session) {
    names.push(item.session.id);
    if (item.session.title) names.push(item.session.title);
    if (item.session.label) names.push(item.session.label);
    if (item.session.handle) names.push(item.session.handle.display, item.session.handle.name);
  } else {
    if (item.taskId) names.push(item.taskId);
    if (item.taskTitle) names.push(item.taskTitle);
  }
  return { tags: item.tags ?? [], names };
}

/**
 * Whether `ch` separates search terms and is trimmed from tags: ASCII TAB
 * through CR (U+0009..U+000D) and the Unicode space separators (`Zs`: U+0020,
 * U+00A0, U+1680, U+2000..U+200A, U+202F, U+205F, U+3000, as of Unicode
 * 16.0). Not U+0085, U+2028, U+2029 or U+FEFF, which JavaScript's `\s` or
 * Rust's `char::is_whitespace` count: the server's `is_inbox_whitespace` is
 * the same set, so both sides split and trim at exactly the same characters.
 * https://www.unicode.org/Public/16.0.0/ucd/extracted/DerivedGeneralCategory.txt
 */
export function isInboxWhitespace(ch: string): boolean {
  const c = ch.codePointAt(0) ?? -1;
  return (
    (c >= 0x09 && c <= 0x0d) ||
    c === 0x20 ||
    c === 0xa0 ||
    c === 0x1680 ||
    (c >= 0x2000 && c <= 0x200a) ||
    c === 0x202f ||
    c === 0x205f ||
    c === 0x3000
  );
}

/** One term as written: its value (quotes removed, escapes read) and the length of its unquoted head. */
interface RawTerm {
  text: string;
  head: number;
}

/** Split `query` into terms at whitespace outside double quotes (module docs, "Grammar"). */
function rawTerms(query: string): RawTerm[] {
  const terms: RawTerm[] = [];
  let current: RawTerm = { text: '', head: 0 };
  // Whether a term is under way (`""` is one, with an empty value), and
  // whether its unquoted head has ended.
  let started = false;
  let headEnded = false;
  let quoted = false;
  const chars = Array.from(query);
  for (let i = 0; i < chars.length; i++) {
    const ch = chars[i]!;
    if (quoted) {
      const next = chars[i + 1];
      if (ch === '\\' && (next === '"' || next === '\\')) {
        current.text += next;
        i++;
      } else if (ch === '"') {
        quoted = false;
      } else {
        current.text += ch;
      }
    } else if (ch === '"') {
      quoted = true;
      started = true;
      headEnded = true;
    } else if (isInboxWhitespace(ch)) {
      if (started) terms.push(current);
      current = { text: '', head: 0 };
      started = false;
      headEnded = false;
    } else {
      current.text += ch;
      started = true;
      if (!headEnded) current.head += ch.length;
    }
  }
  if (started) terms.push(current);
  return terms;
}

/** `raw`'s value after `prefix` when its unquoted head starts with it, ignoring ASCII case. */
function stripPrefix(raw: RawTerm, prefix: string): string | null {
  if (raw.head < prefix.length) return null;
  const start = raw.text.slice(0, prefix.length);
  // ASCII-only comparison, as the Rust side's `eq_ignore_ascii_case`.
  const lowerAscii = start.replace(/[A-Z]/g, c => c.toLowerCase());
  return lowerAscii === prefix ? raw.text.slice(prefix.length) : null;
}

const isTokenChar = (ch: string | undefined) => ch !== undefined && /^[A-Za-z0-9_-]$/.test(ch);

/**
 * Whether `value` occurs in `name` with no token character right before or
 * right after it; every start is tried, overlapping ones included.
 */
function containsWholeToken(name: string, value: string): boolean {
  for (let at = name.indexOf(value); at !== -1; at = name.indexOf(value, at + 1)) {
    if (!isTokenChar(name[at - 1]) && !isTokenChar(name[at + value.length])) return true;
  }
  return false;
}

/** Parse a query into its terms (empty values dropped). */
export function parseInboxSearch(query: string): InboxSearchTerm[] {
  const terms: InboxSearchTerm[] = [];
  for (const raw of rawTerms(query)) {
    const tag = stripPrefix(raw, 'tag:');
    const session = tag === null ? stripPrefix(raw, 'session:') : null;
    const term: InboxSearchTerm =
      tag !== null
        ? { kind: 'tag', value: tag.toLowerCase() }
        : session !== null
          ? { kind: 'session', value: session.toLowerCase() }
          : { kind: 'any', value: raw.text.toLowerCase() };
    if (term.value) terms.push(term);
  }
  return terms;
}

/** Whether `subject` matches every term (an empty search matches everything). */
export function matchesInboxSearch(
  terms: readonly InboxSearchTerm[],
  subject: InboxSearchSubject,
): boolean {
  if (terms.length === 0) return true;
  const tags = subject.tags.map(tag => tag.toLowerCase());
  const names = subject.names.map(name => name.toLowerCase());
  return terms.every(term => {
    switch (term.kind) {
      case 'tag':
        return tags.some(tag => tag === term.value);
      case 'session':
        return names.some(name => containsWholeToken(name, term.value));
      case 'any':
        return (
          tags.some(tag => tag.includes(term.value)) ||
          names.some(name => name.includes(term.value))
        );
    }
  });
}

/** Whether `item` matches the query `query` (parsed each call; parse once for many items). */
export function inboxItemMatches(item: InboxItem, query: string): boolean {
  return matchesInboxSearch(parseInboxSearch(query), inboxSearchSubject(item));
}

/**
 * A matcher for one query, parsed once: `null` when the query searches
 * nothing (every item matches, and no search is active).
 */
export function inboxSearchMatcher(query: string): ((item: InboxItem) => boolean) | null {
  const terms = parseInboxSearch(query);
  if (terms.length === 0) return null;
  return item => matchesInboxSearch(terms, inboxSearchSubject(item));
}

/**
 * `value` written so it parses back as one term with this value: bare when it
 * holds no whitespace, quote or backslash and is not empty, else in double
 * quotes with `\` and `"` escaped (the server's `quote_search_value`).
 */
export function quoteSearchValue(value: string): string {
  const plain =
    value !== '' && !Array.from(value).some(c => isInboxWhitespace(c) || c === '"' || c === '\\');
  return plain ? value : `"${value.replace(/["\\]/g, c => `\\${c}`)}"`;
}

/** The query a tag pill sets (`tag:<tag>`, quoted when it needs to be). */
export function tagSearchQuery(tag: string): string {
  return `tag:${quoteSearchValue(tag)}`;
}

/**
 * The query an originating-session indicator sets: `session:<session id>`.
 * A `session:` term matches whole tokens only, so it finds that session and
 * no other whose id merely contains it; it also finds a session whose name
 * holds the id as a whole token. An item no session raised is searched by its
 * task id.
 */
export function sessionSearchQuery(item: InboxItem): string | null {
  const id = item.session?.id ?? item.taskId;
  return id ? `session:${quoteSearchValue(id)}` : null;
}
