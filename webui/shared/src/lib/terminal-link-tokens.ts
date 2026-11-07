// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Candidate-token matchers for the WebUI terminal links
 * (specs/WebUI-Terminal-Links.md, TLINK-AREQ1).
 *
 * These functions only *recognize* text that may be a link: a URL, a file
 * path (with an optional `:line[:col]`), a session id, or a session handle
 * (`<host>:<name>`, TLINK-AREQ9). They never decide
 * that something IS a link — a token becomes one only after it resolves
 * against the hub's session list or the session's workspace (TLINK-AREQ2,
 * `webui/app/src/lib/terminal-smart-links.ts`). Session *names* are not
 * recognized here: a name is any label the hub knows, so it is found by
 * {@link ../session-link-directory.SessionLinkDirectory.findNames}.
 *
 * The rules lean towards recall for shapes agents really print and against
 * shapes that are common in prose and code (versions, dates, ratios, flags,
 * method calls, e-mail addresses), because every path candidate on a hovered
 * line costs one resolution request.
 *
 * Pure and dependency-free, like the other `lib/` modules.
 */

/** What a recognized token may turn out to be. */
export type TerminalTokenKind = 'url' | 'path' | 'session-id' | 'session-handle';

/** One recognized token in a line of terminal text. */
export interface TerminalToken {
  kind: TerminalTokenKind;
  /** Start offset (UTF-16) of the clickable text in the line. */
  start: number;
  /** End offset (exclusive). */
  end: number;
  /** The clickable text: `line.slice(start, end)`. */
  text: string;
  /**
   * The normalized value: a URL; a path without its `:line[:col]` suffix
   * (and without a diff header's `a/` / `b/` prefix); a session id.
   */
  value: string;
  /** 1-based line from a `:line` suffix (paths only). */
  line?: number;
  /** 1-based column from a `:line:col` suffix (paths only). */
  col?: number;
}

// URLs: an `http(s)` scheme not preceded by a word character, then the
// characters RFC 3986 allows in a URL (https://www.rfc-editor.org/rfc/rfc3986#section-2),
// minus the quote, which in terminal text closes a quoted URL far more often
// than it belongs to one. Non-ASCII is excluded, so box-drawing borders end it.
const URL_RE = /(?<![A-Za-z0-9_])https?:\/\/[A-Za-z0-9\-._~:/?#[\]@!$&()*+,;=%]+/g;

// Characters a path token is made of. Anything else (spaces, quotes, brackets,
// commas, `:` and every non-ASCII glyph such as `⏺`, `⎿`, `│`, `║`) ends it.
const PATH_RUN_RE = /[A-Za-z0-9_.~/+@%-]+/g;
const LOCATION_SUFFIX_RE = /^:(\d{1,7})(?::(\d{1,5}))?/;

// A bare file name: a stem and a lowercase extension that starts with a letter,
// so versions (`0.6.16`, `v1.2`), decimals and property chains ending in a
// capitalized member (`process.env.HOME`) are not file names.
const BARE_FILE_RE = /^[A-Za-z0-9_][A-Za-z0-9_+-]*(?:\.[A-Za-z0-9_+-]+)*\.([a-z][a-z0-9]{0,9})$/;
// Receivers that start a property chain in code far more often than a file
// name: `this.state`, `console.log`, `window.location.href`. Each path
// candidate costs a request, so these are not candidates.
const CODE_RECEIVERS = new Set([
  'this',
  'self',
  'window',
  'document',
  'process',
  'console',
  'props',
  'state',
  'event',
  'err',
  'error',
  'ctx',
  'req',
  'res',
  'options',
  'opts',
  'config',
  'env',
  'module',
  'exports',
  'location',
  'navigator',
  'math',
  'json',
  'object',
  'array',
  'string',
  'promise',
  'os',
  'sys',
  'np',
  'pd',
  'e',
  'el',
]);
const HAS_LETTER_RE = /[A-Za-z]/;

// Session ids (specs/CLI/session.md § "Session id prefixes"): a canonical
// UUID or a short id of 8 to 35 hex digits and `-`, optionally followed by a
// child suffix (`<uuid>.corner-cases`). Bounded on both sides, so it is never
// carved out of a longer hex run, a word or a dotted name.
const SESSION_ID_RE =
  /(?<![A-Za-z0-9_.-])[0-9A-Fa-f](?:[0-9A-Fa-f-]{6,34}[0-9A-Fa-f])(?:\.[A-Za-z0-9_][A-Za-z0-9_-]*)?(?![A-Za-z0-9_-])/g;
const CANONICAL_UUID_RE =
  /^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}/;

// Lines whose `a/` and `b/` path prefixes are git's, not directories
// (https://git-scm.com/docs/diff-format#_generating_patch_text_with_p).
// Agents show diffs indented under their own glyphs (Claude Code: `  ⎿  diff --git`),
// so the header may follow whitespace and those glyphs.
const DIFF_HEADER_RE = /^[\s⎿│└•⏺●]*(?:diff --git |--- |\+\+\+ )/;

/** Sentence punctuation that ends a URL rather than belonging to it. */
const URL_TRAILING = new Set(['.', ',', ';', ':', '!', '?', '*', "'"]);

/**
 * Trim what terminal prose puts after a URL: sentence punctuation, Markdown
 * emphasis, and a closing parenthesis or bracket the URL did not open
 * (`(see https://x/y)` vs. `https://en.wikipedia.org/wiki/Tmux_(software)`).
 */
function trimUrl(candidate: string): string {
  let url = candidate;
  for (;;) {
    const last = url.at(-1);
    if (last === undefined) return url;
    if (URL_TRAILING.has(last)) {
      url = url.slice(0, -1);
      continue;
    }
    const opener = last === ')' ? '(' : last === ']' ? '[' : undefined;
    if (opener) {
      const opens = url.split(opener).length - 1;
      const closes = url.split(last).length - 1;
      if (closes > opens) {
        url = url.slice(0, -1);
        continue;
      }
    }
    return url;
  }
}

/** Whether the browser's URL parser accepts `text` as an `http(s)` URL with a host. */
function isHttpUrl(text: string): boolean {
  try {
    const url = new URL(text);
    return (url.protocol === 'http:' || url.protocol === 'https:') && url.hostname.length > 0;
  } catch {
    return false;
  }
}

function findUrls(text: string): TerminalToken[] {
  const tokens: TerminalToken[] = [];
  for (const match of text.matchAll(URL_RE)) {
    const url = trimUrl(match[0]);
    if (!isHttpUrl(url)) continue;
    const start = match.index;
    tokens.push({ kind: 'url', start, end: start + url.length, text: url, value: url });
  }
  return tokens;
}

/**
 * Whether a run of path characters is shaped like a path an agent cites.
 * `next` is the character after the run (and its location suffix).
 */
function isPathShaped(path: string, next: string | undefined): boolean {
  if (!HAS_LETTER_RE.test(path)) return false; // 2026/11/05, 3/4
  if (path.includes('//')) return false; // comments, scheme remnants
  if (path.endsWith('/')) return false; // a directory: nothing to open
  const anchored =
    path.startsWith('/') ||
    path.startsWith('~/') ||
    path.startsWith('./') ||
    path.startsWith('../');
  if (anchored) return path.length > 1 && !/^[~.]*\/$/.test(path);
  if (path.includes('/')) {
    // A relative path with a directory. One slash and no extension is prose
    // more often than a path (`and/or`, `w/o`); two slashes, or a file with an
    // extension, is a path.
    const lastSegment = path.slice(path.lastIndexOf('/') + 1);
    const slashes = path.split('/').length - 1;
    return slashes >= 2 || BARE_FILE_RE.test(lastSegment);
  }
  // A bare file name.
  if (path.includes('@')) return false; // an e-mail address
  if (next === '(') return false; // a method call: `term.write(`
  const segments = path.split('.');
  if (CODE_RECEIVERS.has(segments[0]!.toLowerCase())) return false;
  if (segments.every(segment => segment.length <= 1)) return false; // `x.y.z`
  const match = BARE_FILE_RE.exec(path);
  if (!match) return false;
  const extension = match[1]!;
  const stem = path.slice(0, path.length - extension.length - 1);
  if (!HAS_LETTER_RE.test(stem)) return false;
  // `e.g`, `i.e`, `U.S`: a one-letter stem with a one-letter extension.
  return stem.replace(/\./g, '').length >= 2 || extension.length >= 2;
}

function findPaths(text: string): TerminalToken[] {
  const tokens: TerminalToken[] = [];
  const inDiffHeader = DIFF_HEADER_RE.test(text);
  for (const match of text.matchAll(PATH_RUN_RE)) {
    let start = match.index;
    let raw = match[0];
    // The run must not continue a word the regex could not see: it starts at
    // a boundary by construction (maximal run), so only a preceding `:` that
    // belongs to a scheme (`ftp://`) needs care, and `//` already rejects it.
    // Sentence-final dots are not part of the path.
    while (raw.endsWith('.')) raw = raw.slice(0, -1);
    if (raw.length === 0) continue;
    let end = start + raw.length;
    let line: number | undefined;
    let col: number | undefined;
    if (end === match.index + match[0].length) {
      const suffix = LOCATION_SUFFIX_RE.exec(text.slice(end));
      if (suffix) {
        line = Number(suffix[1]);
        if (suffix[2] !== undefined) col = Number(suffix[2]);
        end += suffix[0].length;
      }
    }
    if (!isPathShaped(raw, text[end])) continue;
    let value = raw;
    if (inDiffHeader && (raw.startsWith('a/') || raw.startsWith('b/'))) {
      value = raw.slice(2);
      start += 2;
    }
    const token: TerminalToken = {
      kind: 'path',
      start,
      end,
      text: text.slice(start, end),
      value,
    };
    if (line !== undefined && line > 0) token.line = line;
    if (col !== undefined && col > 0) token.col = col;
    tokens.push(token);
  }
  return tokens;
}

function findSessionIds(text: string): TerminalToken[] {
  const tokens: TerminalToken[] = [];
  for (const match of text.matchAll(SESSION_ID_RE)) {
    const id = match[0];
    const head = id.split('.')[0]!;
    // A short id is at most 35 characters; a 36-character id is a canonical UUID.
    if (head.length === 36 && !CANONICAL_UUID_RE.test(head)) continue;
    tokens.push({
      kind: 'session-id',
      start: match.index,
      end: match.index + id.length,
      text: id,
      value: id,
    });
  }
  return tokens;
}

// Session handles (TLINK-AREQ9): `<host>:<name>`, the tmux `host:window`
// slug. The regex finds maximal `run:run` candidates; `matchSessionHandles`
// applies the bounds, because a regex lookahead would backtrack into a
// shorter name (`host:a.b/c` must not yield `host:a`).
const HANDLE_CANDIDATE_RE = /[A-Za-z0-9_.-]+:[A-Za-z0-9_.@-]+/g;
const HANDLE_HOST_RE = /^[A-Za-z0-9][A-Za-z0-9_.-]{0,252}$/;
// A name under specs/Session-Handles.md SH-AREQ2: lowercase, at most one inner
// `@` (`<base>@<manager>`), and for a child session its parent's name and
// `.<suffix>` (SH-AREQ1), so longer than SH-AREQ2's 64 characters.
const HANDLE_NAME_RE = /^[a-z0-9][a-z0-9._-]*(?:@[a-z0-9._-]+)?$/;
const HANDLE_NAME_MAX = 128;
// Before a handle: these make it the tail of an address, a path or `a:b:c`.
const HANDLE_CONTINUES_BEFORE = /[@/~:\p{L}\p{N}]/u;
// After the candidate: a path (`host:dir/file`), a further `:` or a call.
const HANDLE_CONTINUES_AFTER = /[/:(\\\p{L}\p{N}]/u;
const ALL_DIGITS_RE = /^\d+$/;

function matchSessionHandles(text: string): TerminalToken[] {
  const tokens: TerminalToken[] = [];
  for (const match of text.matchAll(HANDLE_CANDIDATE_RE)) {
    const start = match.index;
    const rawEnd = start + match[0].length;
    const before = text[start - 1];
    if (before !== undefined && HANDLE_CONTINUES_BEFORE.test(before)) continue;
    const after = text[rawEnd];
    if (after !== undefined && HANDLE_CONTINUES_AFTER.test(after)) continue;
    // A `.` or `@` ending the name is punctuation (`… to host:name.`).
    const handle = match[0].replace(/[.@]+$/, '');
    const colon = handle.indexOf(':');
    const host = handle.slice(0, colon);
    const name = handle.slice(colon + 1);
    if (!HANDLE_HOST_RE.test(host) || host.endsWith('.')) continue;
    // An all-digit name is a port or a line number (`localhost:3000`).
    if (name.length > HANDLE_NAME_MAX || !HANDLE_NAME_RE.test(name) || ALL_DIGITS_RE.test(name))
      continue;
    tokens.push({
      kind: 'session-handle',
      start,
      end: start + handle.length,
      text: handle,
      value: handle,
    });
  }
  return tokens;
}
/** Whether `[a.start, a.end)` and `[b.start, b.end)` share a character. */
function overlaps(a: TerminalToken, b: TerminalToken): boolean {
  return a.start < b.end && b.start < a.end;
}

/** Tie-break among overlapping candidates: URLs, then longer, then ids for a UUID child. */
function priority(token: TerminalToken): number {
  if (token.kind === 'url') return 3;
  if (
    token.kind === 'session-id' &&
    token.value.includes('.') &&
    CANONICAL_UUID_RE.test(token.value)
  ) {
    return 2;
  }
  return token.kind === 'path' ? 1 : 0;
}

/**
 * Every candidate token in one line of terminal text, left to right and
 * never overlapping. A URL claims its whole extent (a path inside it is part
 * of it); among other overlapping candidates the longer one wins, so a UUID
 * inside a path is part of the path.
 */
export function findTerminalTokens(text: string): TerminalToken[] {
  const candidates = [...findUrls(text), ...findPaths(text), ...findSessionIds(text)];
  candidates.sort(
    (a, b) => priority(b) - priority(a) || b.end - b.start - (a.end - a.start) || a.start - b.start,
  );
  const chosen: TerminalToken[] = [];
  for (const candidate of candidates) {
    if (
      candidate.kind !== 'url' &&
      chosen.some(token => token.kind === 'url' && overlaps(token, candidate))
    ) {
      continue;
    }
    if (chosen.some(token => overlaps(token, candidate))) continue;
    chosen.push(candidate);
  }
  return chosen.sort((a, b) => a.start - b.start);
}

/**
 * The session handles (`<host>:<name>`, TLINK-AREQ9) in one line, left to
 * right. Unlike {@link findTerminalTokens} they are not weighed against the
 * other tokens here: a handle's host may also read as a file name
 * (`Cargo.toml:dependencies`, `mac-mini.local:x`) or a short id
 * (`0f5c77d1:running`), and which one wins depends on whether the hub knows
 * the handle, which only the resolver can tell. A handle inside a URL is part
 * of the URL.
 */
export function findSessionHandles(text: string): TerminalToken[] {
  const urls = findUrls(text);
  return matchSessionHandles(text).filter(handle => !urls.some(url => overlaps(url, handle)));
}
