/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Context breakdown ViewModel (WPAR-AREQ2 of specs/WebUI-PRD.md; SVSB-AREQ3,
 * § Context breakdown of specs/Session-Viewer-Status-Bar.md; LRC-AREQ4 of
 * specs/LLM-Request-Capture.md): the endpoint's rows of the context popup that
 * the `N% ctx` chip opens, below the usage rows the status chips ViewModel draws from the
 * usage-summary stream.
 *
 * **Asked for, never pushed.** The breakdown comes from
 * `GET /api/v1/sessions/{id}/context-breakdown` and may take seconds, because
 * the component that holds the request counts it. It is asked when the popup
 * opens ({@link ContextBreakdownVM.open}) and when the viewer presses Refresh
 * ({@link ContextBreakdownVM.refresh}), and at no other time: a main request that
 * completes only marks the answer stale. This class has no timer and never asks
 * on its own.
 *
 * **Where the stale mark comes from, with no polling and no computation here.**
 * Each frame of the usage-summary stream names the last measurable main request
 * in `context.requestId` (LRC-AREQ3). The page hands that id over
 * ({@link ContextBreakdownVM.setLatestRequestId}); an answer is stale when it
 * describes another request than the latest one. The stream coalesces frames,
 * so the count of main requests that finished since the answer is not known
 * (the status row says "one request old, two, ..."; the web row says that a
 * newer request finished: issues/2026-11-15-the-usage-summary-carries-no-main-request-count-for-the-stale-mark-of-the-context-breakdown.org).
 *
 * **What lives here and what does not.** Every count, path, range, window,
 * lifetime and dollar is a field of the endpoint's answer; this module holds no
 * tokenizer, scaling, price or percentage rule. It words what it is handed: a
 * count as `3.1K` with a `~` where the answer says it is an estimate, ranges as
 * `1-200, 410-460`, durations as `3:04`, and each refusal in the words of the
 * status row (`crates/ah-tui/src/view_model/context_endpoint.rs`).
 *
 * **Architecture Pattern**: framework-free; the ask and the clock are injected,
 * so the class runs under plain unit tests. A view subscribes and renders
 * {@link ContextBreakdownVM.view}.
 */

import {
  readContextBreakdownRefusal,
  type ContextBreakdown,
  type ContextBreakdownCacheLifetime,
  type ContextBreakdownCountingMethod,
  type ContextBreakdownLargestItem,
  type ContextBreakdownLineRange,
  type ContextBreakdownPartKind,
  type ContextBreakdownQuery,
  type ContextBreakdownRefusal,
} from '@agent-harbor/rest-client';

import { format, t, tn } from '../l10n';
import { noFilesLabel } from './context-files-vm.js';

// =============================================================================
// Words and formats (the status row's, as the TUI writes them)
// =============================================================================

/** A token count as the status row shows it: `842`, `3.1K`, `1.2M`, `~` first when estimated. */
export function formatBreakdownCount(tokens: number, estimated: boolean): string {
  let text: string;
  if (tokens >= 1_000_000) text = `${(tokens / 1_000_000).toFixed(1)}M`;
  else if (tokens >= 1_000) text = `${(tokens / 1_000).toFixed(1)}K`;
  else text = String(tokens);
  return estimated ? `~${text}` : text;
}

/** `1-200, 410-460` (a single line `7`), `, ...` when the holder cut the list, nothing when unknown. */
export function formatRanges(
  ranges: readonly ContextBreakdownLineRange[] | null | undefined,
  truncated: boolean | undefined,
): string {
  if (!ranges) return '';
  const text = ranges
    .map(range => (range.start === range.end ? `${range.start}` : `${range.start}-${range.end}`))
    .join(', ');
  return truncated ? `${text}, ...` : text;
}

/** `3:04` for `ms` milliseconds, `1:02:03` from an hour. */
export function formatDuration(ms: number): string {
  const total = Math.floor(Math.max(0, ms) / 1000);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor(total / 60) % 60;
  const seconds = total % 60;
  const pad = (value: number) => value.toString().padStart(2, '0');
  return hours > 0 ? `${hours}:${pad(minutes)}:${pad(seconds)}` : `${minutes}:${pad(seconds)}`;
}

/** The cost if cold as the status row writes it: `$0.0792` under a dollar, else `$12.34`. */
export function formatColdCost(microUsd: number): string {
  const dollars = microUsd / 1_000_000;
  return dollars < 1 ? `$${dollars.toFixed(4)}` : `$${dollars.toFixed(2)}`;
}

/** A part of the request in words; formatted at call time so the locale is current. */
function partLabel(kind: ContextBreakdownPartKind): string {
  switch (kind) {
    case 'system':
      return format(t`System prompt`);
    case 'tools':
      return format(t`Tool definitions`);
    case 'memory':
      return format(t`Memory files`);
    case 'messages':
      return format(t({ ctx: 'context part' })`Messages`);
  }
}

/** A cache lifetime in words. */
function lifetimeLabel(lifetime: ContextBreakdownCacheLifetime): string {
  switch (lifetime) {
    case '5m':
      return format(t({ ctx: 'cache lifetime' })`5 minutes`);
    case '1h':
      return format(t({ ctx: 'cache lifetime' })`1 hour`);
    case 'default':
      return format(t({ ctx: 'cache lifetime' })`provider default`);
    case 'unknown':
      return format(t({ ctx: 'cache lifetime' })`unknown`);
  }
}

/** A counting method in words, as it reads inside the estimate footnote. */
function methodLabel(method: ContextBreakdownCountingMethod): string {
  switch (method) {
    case 'tiktoken':
      // The tokenizer's name, never translated.
      return 'tiktoken';
    case 'claude-legacy-bpe':
      return format(t`the legacy Claude tokenizer`);
    case 'estimated':
      return format(
        t({ comment: 'An estimate: the count of characters divided by four' })`characters / 4`,
      );
  }
}

/** A largest item named by its tool (or media type) and its turn, never by content. */
function largestLabel(item: ContextBreakdownLargestItem): string {
  // A string, so a long session's turn reads `1234` as before, not `1,234`.
  const turn = String(item.turn);
  if (item.kind === 'toolResult') {
    const tool = item.tool;
    return format(
      t({
        comment: 'tool: the tool name (e.g. Bash); turn: the conversation turn number',
      })`${tool} result, turn ${turn}`,
    );
  }
  const mediaType = item.mediaType;
  return format(
    t({
      comment:
        'mediaType: an attachment MIME type (e.g. image/png); turn: the conversation turn number',
    })`${mediaType}, turn ${turn}`,
  );
}

/** The note that the answer describes an earlier request than the latest one. */
function newerRequestWords(): string {
  return format(t`a newer request finished; press Refresh`);
}

/** The refusal of a rate-limited ask with no retry time. */
function tooManyRequestsWords(): string {
  return format(t`too many requests, try again shortly`);
}

/** The refusal of a session or sign-in that is not available. */
function notAvailableWords(): string {
  return format(t({ ctx: 'context breakdown refusal' })`not available`);
}

/** The refusal when the proxy holding the request did not answer. */
function proxyDidNotAnswerWords(): string {
  return format(t`the proxy did not answer`);
}

/** `counting...` while the answer is being counted. */
function countingWords(): string {
  return format(t`counting...`);
}

// =============================================================================
// Errors, in words
// =============================================================================

/** Why the endpoint did not answer, in the status row's words. */
export function refusalWords(refusal: ContextBreakdownRefusal): string {
  switch (refusal.code) {
    case 'body_unavailable':
      switch (refusal.reason) {
        case 'session_ended':
          return format(t`the session has ended, so its request is no longer held`);
        case 'evicted':
          return format(t`the request is no longer held`);
        case 'too_large':
          return format(t`the request was too large to be held`);
        default:
          return format(t`no request of this session was captured here`);
      }
    case 'request_superseded':
      return newerRequestWords();
    case 'too_many_requests': {
      if (refusal.retryAfterSeconds === undefined) return tooManyRequestsWords();
      const seconds = String(refusal.retryAfterSeconds);
      return format(
        t({
          comment: 'seconds: whole seconds before the viewer may ask again (abbreviated "s")',
        })`too many requests, try again in ${seconds}s`,
      );
    }
    case 'unparseable_body':
      return format(t`the held request could not be read`);
    case 'session_not_found':
    case 'unauthorized':
      return notAvailableWords();
    case 'holder_error':
    case 'holder_unreachable':
    case 'holder_timeout':
      return proxyDidNotAnswerWords();
    case 'invalid_request_id':
      return format(t`the viewer asked a malformed question`);
    default:
      break;
  }
  // No `code`: a refusal before the endpoint (the gateway, the sign-in) or no answer at all.
  switch (refusal.status) {
    case 401:
    case 404:
      return notAvailableWords();
    case 409:
      return newerRequestWords();
    case 429:
      return tooManyRequestsWords();
    case 0:
    case 502:
    case 503:
    case 504:
      return proxyDidNotAnswerWords();
    default: {
      const status = String(refusal.status);
      return format(
        t({ comment: 'status: the HTTP status code number' })`the server answered HTTP ${status}`,
      );
    }
  }
}

// =============================================================================
// What a view renders
// =============================================================================

/** A labelled row of the breakdown. */
export interface BreakdownRow {
  label: string;
  value: string;
  /** A row nested under the one above (a tool set under the tools part). */
  indent?: boolean;
}

/** Where the endpoint's rows are. */
export type BreakdownStatus =
  /** Nothing to ask: no main request completed yet, or the popup was never opened. */
  | 'idle'
  /** Asked, not answered: `counting...`. */
  | 'loading'
  /** An answer is on screen. */
  | 'ready'
  /** The endpoint refused, and said so in words. */
  | 'failed';

/** The endpoint's rows of the context popup, frozen at one instant. */
export interface ContextBreakdownView {
  status: BreakdownStatus;
  /** `counting...` while the answer is being counted; the usage rows are already drawn. */
  loadingNote: string | null;
  /** The refusal in words, in place of the rows. */
  errorWords: string | null;
  /** Said above the files when the answer describes an earlier request than the latest one. */
  staleNote: string | null;
  /** Whether the Refresh action is offered (not while an ask is in flight, never without a request). */
  canRefresh: boolean;
  /** The files still in the context, the primary list: `src/foo.rs 1-200, 410-460`, `~3.1K`. */
  files: BreakdownRow[];
  /** `No files` when the answer lists none. */
  filesNote: string | null;
  /** `+N more files` the 200-entry bound left out. */
  filesOmitted: BreakdownRow | null;
  /** System, tool definitions (with each tool set), memory files, messages. */
  parts: BreakdownRow[];
  /** The largest tool results and attachments, then the tool results no file owns. */
  largest: BreakdownRow[];
  /** Lifetime, time left and cost if cold. */
  cache: BreakdownRow[];
  /** The `~` footnote, when any count is an estimate. */
  footnote: string | null;
  /** Whether a time left is counting down, so the view should call {@link ContextBreakdownVM.tick} each second. */
  ticking: boolean;
}

/**
 * The cost of the next request after an account switch, as the breakdown endpoint
 * serves it ({@link ContextBreakdownVM.coldCost}).
 */
export type ColdCost =
  | { kind: 'counting' }
  | { kind: 'unknown' }
  | { kind: 'expired' }
  | { kind: 'warm'; microUsd: number };

const EMPTY_VIEW: ContextBreakdownView = {
  status: 'idle',
  loadingNote: null,
  errorWords: null,
  staleNote: null,
  canRefresh: false,
  files: [],
  filesNote: null,
  filesOmitted: null,
  parts: [],
  largest: [],
  cache: [],
  footnote: null,
  ticking: false,
};

/** How an estimated answer is footnoted. */
function estimateFootnote(answer: ContextBreakdown): string | null {
  if (!answer.counting.estimated) return null;
  const method = methodLabel(answer.counting.method);
  return format(
    t({
      comment:
        "method: how the share was counted, e.g. 'tiktoken', 'the legacy Claude tokenizer' or 'characters / 4'",
    })`~ estimated: each count is ${method}'s share of the provider's total`,
  );
}

/**
 * The rows of one answer. `elapsedMs` is how long ago this viewer received it:
 * the time left before the cache expires is a duration at the moment of the
 * answer, counted down against the viewer's own clock from its receipt, and
 * `expired` at zero.
 */
export function breakdownRows(
  answer: ContextBreakdown,
  elapsedMs: number,
): Pick<
  ContextBreakdownView,
  'files' | 'filesNote' | 'filesOmitted' | 'parts' | 'largest' | 'cache' | 'footnote' | 'ticking'
> {
  const files: BreakdownRow[] = answer.files.map(file => {
    const ranges = formatRanges(file.ranges, file.rangesTruncated);
    return {
      label: ranges ? `${file.path} ${ranges}` : file.path,
      value: formatBreakdownCount(file.tokens, file.estimated),
    };
  });

  const parts: BreakdownRow[] = [];
  for (const part of answer.parts) {
    parts.push({
      label: partLabel(part.kind),
      value: formatBreakdownCount(part.tokens, part.estimated),
    });
    // The tools part is shown by set: built-in and each MCP server.
    if (part.kind === 'tools') {
      for (const set of answer.toolSets) {
        parts.push({
          label: `${set.label} (${set.tools})`,
          value: formatBreakdownCount(set.tokens, part.estimated),
          indent: true,
        });
      }
    }
  }

  const largest: BreakdownRow[] = answer.largestItems.map(item => ({
    label: largestLabel(item),
    value: formatBreakdownCount(item.tokens, item.estimated),
  }));
  if (answer.otherToolResults.count > 0) {
    const count = String(answer.otherToolResults.count);
    largest.push({
      label: format(
        t({
          comment: 'count: how many other tool results there are',
        })`Other tool results (${count})`,
      ),
      value: formatBreakdownCount(answer.otherToolResults.tokens, answer.counting.estimated),
    });
  }

  const cache: BreakdownRow[] = [
    { label: format(t({ ctx: 'cache' })`Lifetime`), value: lifetimeLabel(answer.cache.lifetime) },
  ];
  let ticking = false;
  if (answer.cache.expiresInMs !== undefined) {
    const left = Math.max(0, answer.cache.expiresInMs - Math.max(0, elapsedMs));
    const expired = answer.cache.expired || left === 0;
    ticking = !expired;
    cache.push({
      label: format(t({ ctx: 'cache' })`Expires in`),
      value: expired ? format(t({ ctx: 'cache' })`expired`) : formatDuration(left),
    });
  }
  if (answer.costIfColdMicroUsd !== undefined) {
    cache.push({
      label: format(t`Cost if cold`),
      value: formatColdCost(answer.costIfColdMicroUsd),
    });
  }

  const count = answer.filesOmitted.count;
  return {
    files,
    filesNote: files.length === 0 ? noFilesLabel() : null,
    filesOmitted:
      count > 0
        ? {
            // The English says "files" for any count, as it always has.
            label: format(
              tn(
                '+{$count} more files',
                '+{$count} more files',
                { count },
                {
                  comment: 'count: files the 200-entry bound of the answer left out',
                },
              ),
            ),
            value: formatBreakdownCount(answer.filesOmitted.tokens, answer.counting.estimated),
          }
        : null,
    parts,
    largest,
    cache,
    footnote: estimateFootnote(answer),
    ticking,
  };
}

// =============================================================================
// The ViewModel
// =============================================================================

/** The services the ViewModel needs; the page's services supply the live ones. */
export interface ContextBreakdownServices {
  /**
   * Asks `GET /api/v1/sessions/{id}/context-breakdown`; a refusal rejects with
   * the REST client's `ApiClientError`.
   */
  fetchBreakdown(sessionId: string, query: ContextBreakdownQuery): Promise<ContextBreakdown>;
  /** The viewer's clock in Unix milliseconds (counts the cache's time left down). */
  now(): number;
}

type Entry =
  | { kind: 'loading' }
  | { kind: 'ready'; answer: ContextBreakdown; receivedAtMs: number }
  | { kind: 'failed'; refusal: ContextBreakdownRefusal };

/** The answers kept; the oldest go first, so a long session holds a bounded number. */
export const KEPT_ENTRIES = 8;

/** See the module comment. */
export class ContextBreakdownVM {
  /** Per `(session, requestId)`, in the order asked. */
  private readonly entries = new Map<string, Entry>();
  private sessionId: string | null = null;
  private latestRequestId: string | null = null;
  /** The key of the answer on screen: the last one received for this session. */
  private shownKey: string | null = null;
  /** How many asks went out, for the tests of "asks nothing a second time". */
  private askCount = 0;
  private readonly listeners = new Set<() => void>();
  /** Bumps when the session changes, so a late answer for an earlier session is dropped. */
  private generation = 0;

  constructor(private readonly services: ContextBreakdownServices) {}

  /** How many asks went out since the ViewModel was made. */
  get asks(): number {
    return this.askCount;
  }

  /** Calls `listener` after every change; returns the unsubscribe. */
  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** The popup's session. A different session forgets what was shown, not what was kept. */
  setSession(sessionId: string | null): void {
    if (sessionId === this.sessionId) return;
    this.generation += 1;
    this.sessionId = sessionId;
    this.latestRequestId = null;
    this.shownKey = null;
    this.notify();
  }

  /**
   * The request of the usage-summary stream's last frame (`context.requestId`, the
   * last measurable main request), `null` before one completed. It only marks
   * the answer stale; it never asks.
   */
  setLatestRequestId(requestId: string | null): void {
    if (requestId === this.latestRequestId) return;
    this.latestRequestId = requestId;
    this.notify();
  }

  /**
   * The popup opened: asks for the latest main request, unless its answer is
   * kept or being counted. An earlier refusal is asked about again (an error is
   * not an answer). Asks nothing before a main request completed.
   */
  open(): void {
    const key = this.keyOf(this.latestRequestId);
    if (!key) return;
    const entry = this.entries.get(key);
    if (entry?.kind === 'loading' || entry?.kind === 'ready') return;
    this.ask(this.latestRequestId, false);
  }

  /**
   * Refresh: asks again for the latest main request. When its answer is already
   * kept the holder recomputes it (`refresh=true`, at most once a minute); after
   * a `409` the holder is asked for the request it keeps, without a `requestId`.
   */
  refresh(): void {
    const key = this.keyOf(this.latestRequestId);
    if (!key) return;
    const entry = this.entries.get(key);
    if (entry?.kind === 'loading') return;
    if (entry?.kind === 'failed' && entry.refusal.code === 'request_superseded') {
      this.ask(undefined, false, key);
      return;
    }
    this.ask(this.latestRequestId, entry?.kind === 'ready');
  }

  /**
   * Re-renders the rows against the clock, so the time left counts down. It asks
   * nothing; a view calls it each second while {@link ContextBreakdownView.ticking}.
   */
  tick(): void {
    this.notify();
  }

  /** The endpoint's rows as they stand now. */
  view(): ContextBreakdownView {
    const key = this.keyOf(this.latestRequestId);
    const latest = key ? this.entries.get(key) : undefined;
    const shown = this.shownKey ? this.entries.get(this.shownKey) : undefined;
    const shownAnswer = shown?.kind === 'ready' ? shown : undefined;

    if (latest?.kind === 'failed') {
      return {
        ...EMPTY_VIEW,
        status: 'failed',
        errorWords: refusalWords(latest.refusal),
        canRefresh: true,
      };
    }
    if (latest?.kind === 'ready') return this.readyView(latest, false);
    if (latest?.kind === 'loading') {
      // An older answer stays on screen, marked stale, while the new one is counted.
      if (shownAnswer && shownAnswer.answer.requestId !== this.latestRequestId) {
        return { ...this.readyView(shownAnswer, true), loadingNote: countingWords() };
      }
      return { ...EMPTY_VIEW, status: 'loading', loadingNote: countingWords() };
    }
    // Nothing asked for the latest request: the last answer, if any, is stale.
    if (shownAnswer) return this.readyView(shownAnswer, false);
    return EMPTY_VIEW;
  }

  /**
   * What the endpoint serves of the cost of rewriting the cached prefix, for the
   * account switch's confirmation (SVSB § Account popup, "The confirmation"). It is
   * the TUI's `SwitchCost::from_endpoint`: `counting` while the latest request's
   * breakdown is being counted; `unknown` when it is unavailable, refused, serves no
   * cost, or nothing was asked; `expired` when the cache's lifetime has passed (its
   * `expired` flag, or its `expiresInMs` counted down against the viewer's clock
   * from the answer's receipt, even when the answer has a cost); else the cost if
   * cold. An answer that describes an earlier request than the latest (stale)
   * still prices the cached prefix the holder keeps, so it is used. No price or
   * cache rule is held here: it words what the endpoint served.
   */
  coldCost(): ColdCost {
    const key = this.keyOf(this.latestRequestId);
    const latest = key ? this.entries.get(key) : undefined;
    if (latest?.kind === 'loading') return { kind: 'counting' };
    if (latest?.kind === 'failed') return { kind: 'unknown' };
    const shown = this.shownKey ? this.entries.get(this.shownKey) : undefined;
    const entry = latest?.kind === 'ready' ? latest : shown?.kind === 'ready' ? shown : undefined;
    if (!entry) return { kind: 'unknown' };
    const { cache, costIfColdMicroUsd } = entry.answer;
    const elapsed = Math.max(0, this.services.now() - entry.receivedAtMs);
    const countedOut =
      cache.expiresInMs !== undefined && Math.max(0, cache.expiresInMs - elapsed) === 0;
    if (cache.expired || countedOut) return { kind: 'expired' };
    return costIfColdMicroUsd === undefined
      ? { kind: 'unknown' }
      : { kind: 'warm', microUsd: costIfColdMicroUsd };
  }

  /** The rows of a kept answer; `counting` when a newer one is being counted meanwhile. */
  private readyView(
    entry: { answer: ContextBreakdown; receivedAtMs: number },
    counting: boolean,
  ): ContextBreakdownView {
    const stale = this.latestRequestId !== null && entry.answer.requestId !== this.latestRequestId;
    return {
      ...EMPTY_VIEW,
      ...breakdownRows(entry.answer, this.services.now() - entry.receivedAtMs),
      status: 'ready',
      staleNote: stale ? format(t`stale: a newer request finished; press Refresh`) : null,
      canRefresh: !counting,
    };
  }

  private keyOf(requestId: string | null | undefined): string | null {
    return this.sessionId !== null && requestId ? `${this.sessionId}\u0000${requestId}` : null;
  }

  /**
   * Asks the endpoint. `requestId` names the request wanted (`undefined`: the one
   * the holder keeps); the answer is kept under the id asked for and under the
   * id it describes.
   */
  private ask(requestId: string | null | undefined, refresh: boolean, askedKey?: string): void {
    const sessionId = this.sessionId;
    const key = askedKey ?? this.keyOf(requestId);
    if (sessionId === null || key === null) return;
    const generation = this.generation;
    this.askCount += 1;
    this.remember(key, { kind: 'loading' });
    this.notify();
    const query: ContextBreakdownQuery = {};
    if (requestId) query.requestId = requestId;
    if (refresh) query.refresh = true;
    void this.services.fetchBreakdown(sessionId, query).then(
      answer => {
        if (generation !== this.generation) return;
        const entry: Entry = { kind: 'ready', answer, receivedAtMs: this.services.now() };
        const describes = this.keyOf(answer.requestId);
        if (describes) this.remember(describes, entry);
        this.remember(key, entry);
        this.shownKey = describes ?? key;
        this.notify();
      },
      (error: unknown) => {
        if (generation !== this.generation) return;
        this.remember(key, { kind: 'failed', refusal: readContextBreakdownRefusal(error) });
        this.notify();
      },
    );
  }

  /** Stores `entry`, dropping the oldest entries beyond {@link KEPT_ENTRIES} (never the one on screen). */
  private remember(key: string, entry: Entry): void {
    // Re-inserting moves the key to the end, which is "most recently used".
    this.entries.delete(key);
    this.entries.set(key, entry);
    for (const oldest of this.entries.keys()) {
      if (this.entries.size <= KEPT_ENTRIES) break;
      if (oldest !== key && oldest !== this.shownKey) this.entries.delete(oldest);
    }
  }

  private notify(): void {
    for (const listener of [...this.listeners]) listener();
  }
}
