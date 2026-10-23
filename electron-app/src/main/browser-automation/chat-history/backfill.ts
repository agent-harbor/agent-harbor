/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Chat-history backfill: discover a signed-in account's conversations and
 * extract them as Markdown turns plus the provider's raw payload.
 *
 * Each provider is read through the JSON endpoints its own web app uses,
 * from inside the signed-in page (see `page-fetch.ts`). The raw response
 * bodies are kept verbatim as the thread's {@link ChatSourceCapture}, and the
 * per-provider normalizers (`chatgpt.ts`, `claude.ts`, `grok.ts`,
 * `gemini.ts`) turn them into Markdown turns with citations.
 *
 * Every request to the provider, listing pages included, goes through one
 * {@link PacedQueue} per call: one request at a time, spaced, retried with
 * backoff, and stopped as soon as the provider throttles the account. What
 * the stop leaves unread is returned as `deferred`, for a later run
 * (`specs/Encrypted-Chat-History-Database.md` §6.6).
 *
 * A listing that fails or comes back empty is never reported as an empty
 * account on its own: the login is checked again ({@link settleListing}),
 * because a signed-out page lists nothing too. Only a listing endpoint that
 * failed for a reason other than throttling, on a page confirmed signed in,
 * falls back to scraping the sidebar and the rendered conversations (without
 * a source capture); the result then says `listingSource: 'page'`.
 * Conversations whose reads fail are returned as `failures`, so the CLI can
 * report the sweep as `partial` or `throttled` instead of `ok`.
 *
 * The RPC contract (`backfillThreads`) and the stored turn schema are
 * specified in `specs/Encrypted-Chat-History-Database.md`.
 */

import type { Frame, Page } from 'playwright';
import type { ChatServiceAdapter } from '../adapters/base-adapter.js';
import type { ChatSummary, LoginStatus } from '../adapters/types.js';
import { GeminiAdapter } from '../adapters/gemini/index.js';
import {
  assignExchangeTimesToTurns,
  exchangeTimesFromPages,
  fetchGeminiConversationPages,
  fetchGeminiConversationPagesWithStatus,
} from '../adapters/gemini/history-rpc.js';
import { applySidebarRankTimes } from '../backfill-times.js';
import { CHATGPT_SOURCE_SCHEMA, chatGptTimeToIso, parseChatGptConversation } from './chatgpt.js';
import { CLAUDE_SOURCE_SCHEMA, parseClaudeConversation } from './claude.js';
import { GEMINI_SOURCE_SCHEMA, parseGeminiConversationTurns } from './gemini.js';
import { GROK_SOURCE_SCHEMA, parseGrokConversation } from './grok.js';
import { formatTurnsMarkdown, type ChatSourceCapture, type NormalizedTurn } from './markdown.js';
import {
  NO_SESSION_TOKEN,
  pageFetchTexts,
  type PacingConfig,
  type PacingState,
  type PageFetchBatch,
  type PageFetchRequest,
  type PageFetchResult,
  type ThrottleStop,
} from './page-fetch.js';

export type { ThrottleStop } from './page-fetch.js';

/** A turn in the `backfillThreads` response. */
export interface BackfillTurn extends NormalizedTurn {
  /** Position in the conversation, from 0. */
  index: number;
}

/** A conversation in the `backfillThreads` response. */
export interface BackfillThread {
  id: string;
  title: string;
  url: string;
  createdAt?: string;
  updatedAt?: string;
  /** Set when the times are approximate (see `applySidebarRankTimes`). */
  timestampSource?: 'sidebar_rank';
  model?: string;
  workspaceId?: string;
  /**
   * `fetchConversations` only: the account context the read was sent under
   * (a ChatGPT account id or `default`, a Claude organization uuid).
   */
  accountContext?: string;
  turns: BackfillTurn[];
  /** The whole conversation as `## User` / `## Assistant` Markdown. */
  markdown: string;
  /** The provider's raw payload; absent for page-scraped conversations. */
  source?: ChatSourceCapture;
}

/** A conversation found while listing, extracted or not. */
export interface DiscoveredThread {
  id: string;
  title?: string;
  url?: string;
  createdAt?: string;
  updatedAt?: string;
  workspaceId?: string;
}

/** A listed conversation that could not be read. */
export interface BackfillFailure {
  id: string;
  /** HTTP status of the last attempt (0 when the request never completed). */
  status: number;
  error?: string;
  /** ChatGPT only: the account context of the last read (an account id, or `default`). */
  accountContext?: string;
}

/** Where the conversation list came from. */
export type ListingSource = 'api' | 'page';

export interface BackfillResult {
  accountEmail?: string;
  discovered: DiscoveredThread[];
  threads: BackfillThread[];
  /** Listed conversations (not skipped) whose reads failed. */
  failures: BackfillFailure[];
  /** How many of `failures` were refused by rate limiting (see {@link countThrottled}). */
  throttledCount: number;
  /** Listed conversations (not skipped) not attempted because the call stopped early. */
  deferred: string[];
  /** Set when the call stopped because the provider throttles the account. */
  throttleStop?: ThrottleStop;
  /** `page` when the endpoint listing failed and the page was scraped instead. */
  listingSource: ListingSource;
}

/**
 * The profile turned out to be signed out after the listing (see
 * {@link settleListing}). The automation host reports it as JSON-RPC
 * `AuthenticationFailed` (-32003), like a failed login check before the
 * listing.
 */
export class BackfillNotAuthenticatedError extends Error {
  readonly provider: string;
  readonly listing: 'empty' | 'failed';
  readonly loginStatus: LoginStatus['status'];

  constructor(provider: string, listing: 'empty' | 'failed', loginStatus: LoginStatus['status']) {
    super(
      `Not authenticated with ${provider}: the conversation listing ${
        listing === 'empty' ? 'came back empty' : 'failed'
      } and the login check found a signed-out page (status=${loginStatus})`,
    );
    this.name = 'BackfillNotAuthenticatedError';
    this.provider = provider;
    this.listing = listing;
    this.loginStatus = loginStatus;
  }
}

/**
 * The listing failed, or came back empty on a page whose login could not be
 * confirmed. Never turned into an empty list: the CLI reports it as `error`.
 */
export class BackfillListingError extends Error {
  readonly provider: string;
  readonly reason: string;
  readonly loginStatus: LoginStatus['status'];

  constructor(provider: string, reason: string, loginStatus: LoginStatus['status']) {
    super(`Listing ${provider} conversations failed: ${reason} (login status=${loginStatus})`);
    this.name = 'BackfillListingError';
    this.provider = provider;
    this.reason = reason;
    this.loginStatus = loginStatus;
  }
}

/** How a provider's conversation listing ended. */
export type ListingState =
  | { kind: 'listed' }
  /** The listing answered, with no conversations. */
  | { kind: 'empty' }
  /** The listing got no answer, or threw. */
  | { kind: 'failed'; error: string };

/** The {@link ListingState} for `count` conversations found. */
export function listingState(count: number, answered: boolean, error: string): ListingState {
  if (count > 0) return { kind: 'listed' };
  return answered ? { kind: 'empty' } : { kind: 'failed', error };
}

/**
 * Decide what an empty or failed listing means, by checking the login again.
 *
 * - a signed-out page: {@link BackfillNotAuthenticatedError};
 * - a failed listing on a page that still looks signed in (or whose login is
 *   unknown): {@link BackfillListingError};
 * - an empty listing on a page confirmed signed in: an empty account, so the
 *   sweep goes on and reports zero conversations;
 * - an empty listing whose login cannot be confirmed: {@link BackfillListingError}.
 *
 * Specified in `specs/Encrypted-Chat-History-Database.md` §6.5.
 */
export async function settleListing(
  ctx: Pick<BackfillContext, 'checkLogin' | 'log'>,
  provider: string,
  state: ListingState,
): Promise<void> {
  if (state.kind === 'listed') return;
  const login = await ctx.checkLogin().catch((): LoginStatus => ({ status: 'unknown' }));
  ctx.log?.(
    `[backfill] ${provider} listing ${state.kind}; login re-check: ${login.status}` +
      (state.kind === 'failed' ? ` (${state.error})` : ''),
  );
  if (login.status === 'not_authenticated') {
    throw new BackfillNotAuthenticatedError(provider, state.kind, login.status);
  }
  if (state.kind === 'failed') {
    throw new BackfillListingError(provider, state.error, login.status);
  }
  if (login.status !== 'authenticated') {
    throw new BackfillListingError(
      provider,
      'the listing came back empty and the login check could not confirm a signed-in page',
      login.status,
    );
  }
}

/**
 * Failures refused by rate limiting: every HTTP 429, and every 403 once the
 * sweep has seen a 429 (ChatGPT turns a throttled burst into 403s).
 * `saw429` covers a 429 that was retried successfully or came in an earlier
 * chunk.
 */
export function countThrottled(failures: readonly BackfillFailure[], saw429 = false): number {
  const seen = saw429 || failures.some(f => f.status === 429);
  return failures.filter(f => f.status === 429 || (seen && f.status === 403)).length;
}

function errorMessage(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** The {@link BackfillFailure} of a target whose read returned no body. */
function fetchFailure(id: string, result: PageFetchResult | undefined): BackfillFailure {
  return {
    id,
    status: result?.status ?? 0,
    error: result?.error ?? (result ? `HTTP ${result.status}` : 'not requested'),
  };
}

export interface BackfillContext {
  frame: Frame;
  page: Page;
  adapter: ChatServiceAdapter;
  /** Most conversations to extract. */
  maxThreads: number;
  /** Conversation ids already captured (skipped unless re-extraction is forced). */
  skip: ReadonlySet<string>;
  /**
   * The provider's login check, re-run when a listing fails or comes back
   * empty ({@link settleListing}). The automation host polls the adapter's
   * `verifyLogin` until it settles.
   */
  checkLogin: () => Promise<LoginStatus>;
  /** Progress lines (stderr in the automation host). */
  log?: (line: string) => void;
  /** Least time between the starts of two requests (§6.6); {@link DEFAULT_REQUEST_SPACING_MS} when absent. */
  requestSpacingMs?: number;
  /** A previous chunk of this sweep saw an HTTP 429, so a 403 stops the call. */
  throttledEarlier?: boolean;
  /** `Date.now()` value no wait may cross, so the call returns before its RPC times out. */
  deadlineMs?: number;
  /**
   * Overrides of the fixed pacing constants. Only tests set these, to keep
   * backoffs short; production uses {@link DEFAULT_PACING}.
   */
  pacing?: Partial<Omit<PacingConfig, 'spacingMs'>>;
}

/** Default least time between two request starts (`[ask] backfill-request-spacing-ms`). */
export const DEFAULT_REQUEST_SPACING_MS = 2000;

/** Largest accepted spacing (10 minutes); a larger value is a mistake, not a policy. */
export const MAX_REQUEST_SPACING_MS = 600_000;

/** The fixed pacing constants of §6.6. */
export const DEFAULT_PACING: Omit<PacingConfig, 'spacingMs'> = {
  spacingJitter: 0.5,
  maxAttempts: 6,
  backoffBaseMs: 2000,
  backoffCapMs: 120_000,
  retryJitterMs: 1000,
  retryAfterCeilingSecs: 900,
  timeoutMs: 30_000,
};

/** Requests per in-page call; bounds the size of one evaluate result. */
const DETAIL_BATCH = 12;

/**
 * The request queue of one `backfillThreads` call: every request to the
 * provider goes through it, one at a time, in in-page batches of
 * {@link pageFetchTexts}. It carries the pacing state between those calls
 * and remembers why it stopped; once stopped it sends nothing more.
 */
export class PacedQueue {
  private state: PacingState;
  private readonly pacing: PacingConfig;
  /** Set once the provider throttled the account; nothing is sent after it. */
  throttleStop?: ThrottleStop;
  /** Set once the next request would not have finished before the deadline. */
  outOfTime = false;
  /** ChatGPT only: the email of the signed-in session. */
  sessionEmail?: string;
  /** ChatGPT only: the signed-in user's id (`user.id` of the session endpoint). */
  sessionUserId?: string;

  constructor(private readonly ctx: BackfillContext) {
    this.state = { lastStartMs: 0, saw429: ctx.throttledEarlier === true };
    this.pacing = {
      ...DEFAULT_PACING,
      ...ctx.pacing,
      spacingMs: ctx.requestSpacingMs ?? DEFAULT_REQUEST_SPACING_MS,
    };
  }

  /** Whether the queue stopped sending (throttled, or out of time). */
  get stopped(): boolean {
    return this.throttleStop !== undefined || this.outOfTime;
  }

  /** Whether this call saw an HTTP 429, or was told an earlier chunk did. */
  get saw429(): boolean {
    return this.state.saw429;
  }

  /**
   * Start a new request of a long-lived host session
   * (`specs/Chat-History-Sync-State.md` §5): an earlier request's time
   * budget no longer applies, and a CLI that saw a 429 in an earlier host
   * makes a 403 a stop here too. The spacing and the 429 state carry over.
   */
  beginRequest(throttledEarlier: boolean): void {
    this.outOfTime = false;
    if (throttledEarlier) this.state = { ...this.state, saw429: true };
  }

  /**
   * Send `requests` in order, logging progress under `label`. The map holds
   * a result for every request that was attempted; after a stop the rest
   * are absent.
   */
  async fetch(
    label: string,
    requests: PageFetchRequest[],
    chatgptAuth = false,
  ): Promise<Map<string, PageFetchResult>> {
    const out = new Map<string, PageFetchResult>();
    for (let i = 0; i < requests.length && !this.stopped; i += DETAIL_BATCH) {
      const batch = requests.slice(i, i + DETAIL_BATCH);
      const answer: PageFetchBatch = await this.ctx.frame
        .evaluate(pageFetchTexts, {
          requests: batch,
          pacing: this.pacing,
          state: this.state,
          deadlineMs: this.ctx.deadlineMs,
          chatgptAuth,
        })
        .catch(
          (e: unknown): PageFetchBatch => ({
            // The page went away mid-call (a navigation, a crash): every
            // request of the batch counts as attempted and failed.
            results: batch.map(r => ({ key: r.key, status: 0, error: errorMessage(e) })),
            state: { ...this.state, lastStartMs: Date.now() },
          }),
        );
      this.state = answer.state;
      this.sessionEmail = answer.sessionEmail ?? this.sessionEmail;
      this.sessionUserId = answer.sessionUserId ?? this.sessionUserId;
      if (answer.throttleStop) this.throttleStop = answer.throttleStop;
      if (answer.outOfTime) this.outOfTime = true;
      for (const r of answer.results) out.set(r.key, r);
      const failed = answer.results.filter(r => r.text === undefined);
      if (requests.length > 1) {
        this.ctx.log?.(
          `[backfill] ${label}: ${Math.min(i + answer.results.length, requests.length)}/${requests.length}` +
            (failed.length
              ? ` (${failed.length} failed: ${[...new Set(failed.map(f => f.error))].join(', ')})`
              : ''),
        );
      }
    }
    if (this.throttleStop) {
      this.ctx.log?.(
        `[backfill] ${label}: throttled (HTTP ${this.throttleStop.status}` +
          (this.throttleStop.retryAfterSecs !== undefined
            ? `, retry after ${this.throttleStop.retryAfterSecs} s`
            : '') +
          '); no further requests in this call',
      );
    } else if (this.outOfTime) {
      this.ctx.log?.(`[backfill] ${label}: out of time for this call; the rest is deferred`);
    }
    return out;
  }

  /** Send one request; `undefined` when the queue had stopped before it was sent. */
  async fetchOne(
    request: PageFetchRequest,
    chatgptAuth = false,
  ): Promise<PageFetchResult | undefined> {
    return (await this.fetch(request.key, [request], chatgptAuth)).get(request.key);
  }

  /**
   * For work outside {@link pageFetchTexts} (opening a page, a Gemini RPC):
   * wait until the spacing since the last request start has passed, and
   * count this as a start. False when the queue stopped or the wait would
   * cross the deadline.
   */
  async space(): Promise<boolean> {
    if (this.stopped) return false;
    const gap = this.pacing.spacingMs * (1 + Math.random() * this.pacing.spacingJitter);
    const wait = this.state.lastStartMs > 0 ? this.state.lastStartMs + gap - Date.now() : 0;
    if (this.ctx.deadlineMs !== undefined && Date.now() + Math.max(0, wait) > this.ctx.deadlineMs) {
      this.outOfTime = true;
      return false;
    }
    if (wait > 0) await new Promise(resolve => setTimeout(resolve, wait));
    this.state = { ...this.state, lastStartMs: Date.now() };
    return true;
  }
}

/** Listed ids (not skipped) that `settled` does not cover, once the queue stopped. */
function deferredIds(
  ctx: BackfillContext,
  queue: PacedQueue,
  listed: Iterable<string>,
  settled: ReadonlySet<string>,
): string[] {
  if (!queue.stopped) return [];
  return [...listed].filter(id => !ctx.skip.has(id) && !settled.has(id));
}

/** Ids whose processing finished: a result, a thread, or a failure. */
function settledIds(
  results: Iterable<string>,
  threads: Iterable<string>,
  failures: readonly BackfillFailure[],
): Set<string> {
  return new Set([...results, ...threads, ...failures.map(f => f.id)]);
}

/** Assemble a {@link BackfillResult}, counting the throttled failures. */
function backfillResult(
  queue: PacedQueue,
  accountEmail: string | undefined,
  discovered: DiscoveredThread[],
  threads: BackfillThread[],
  failures: BackfillFailure[],
  deferred: string[],
  listingSource: ListingSource,
): BackfillResult {
  return {
    accountEmail,
    discovered,
    threads,
    failures,
    throttledCount: countThrottled(failures, queue.saw429),
    deferred,
    throttleStop: queue.throttleStop,
    listingSource,
  };
}

function parseJson(text: string | undefined): unknown {
  if (text === undefined) return undefined;
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

function capture(provider: string, schema: string, body: string): ChatSourceCapture {
  return { provider, schema, capturedAt: new Date().toISOString(), body };
}

/** Number the turns and attach the conversation Markdown. */
function finishThread(
  base: Omit<BackfillThread, 'turns' | 'markdown'>,
  turns: readonly NormalizedTurn[],
): BackfillThread | undefined {
  if (turns.length === 0) return undefined;
  const numbered = turns.map((t, index) => ({ index, ...t }));
  return { ...base, turns: numbered, markdown: formatTurnsMarkdown(numbered) };
}

/** Turn a stored `## User` / `## Assistant` document back into turns. */
export function markdownToTurns(md: string): NormalizedTurn[] {
  const turns: NormalizedTurn[] = [];
  const sections = md.split(/^## (User|Assistant|System)\s*$/m);
  for (let i = 1; i + 1 < sections.length; i += 2) {
    const body = sections[i + 1].trim();
    if (!body) continue;
    const header = sections[i].trim().toLowerCase();
    const role = header === 'user' ? 'user' : header === 'assistant' ? 'assistant' : 'system';
    turns.push({ role, content: body });
  }
  if (turns.length === 0 && md.trim()) turns.push({ role: 'assistant', content: md.trim() });
  return turns;
}

/**
 * Page-scraping fallback: list from the sidebar and extract each opened
 * conversation, spaced like the endpoint reads. A conversation that fails to
 * open or extract is added to `failures`.
 */
async function domFallback(
  ctx: BackfillContext,
  queue: PacedQueue,
  discovered: Map<string, DiscoveredThread>,
  extracted: Map<string, BackfillThread>,
  failures: BackfillFailure[],
  urlFor: (id: string) => string,
): Promise<void> {
  const listed = await ctx.adapter
    .listThreads(ctx.frame, { limit: ctx.maxThreads })
    .catch(() => []);
  for (const item of listed) {
    if (!discovered.has(item.id)) {
      discovered.set(item.id, { id: item.id, title: item.title, url: item.url || urlFor(item.id) });
    }
  }
  const targets = [...discovered.values()]
    .filter(d => !ctx.skip.has(d.id) && !extracted.has(d.id))
    .slice(0, Math.max(0, ctx.maxThreads - extracted.size));
  for (const target of targets) {
    if (!(await queue.space())) break;
    try {
      await ctx.adapter.openConversation(ctx.frame, target.id);
      await ctx.page.waitForLoadState('networkidle', { timeout: 10000 }).catch(() => undefined);
      const thread = finishThread(
        {
          id: target.id,
          title: target.title || target.id,
          url: target.url || urlFor(target.id),
          updatedAt: target.updatedAt,
          workspaceId: target.workspaceId,
        },
        markdownToTurns(await ctx.adapter.extractConversationMarkdown(ctx.frame)),
      );
      if (thread) extracted.set(target.id, thread);
    } catch (e) {
      failures.push({ id: target.id, status: 0, error: errorMessage(e) });
    }
  }
}

/**
 * Settle an endpoint listing before any conversation is read
 * (§6.5, and §6.6 "Page-scraped fallback is `partial`"):
 *
 * - something listed, or the listing was throttled: `api`, nothing more to
 *   do (a throttled listing is never followed by a scrape);
 * - the listing answered with no conversations: {@link settleListing};
 * - the listing failed: the login is checked again. A signed-out page is
 *   {@link BackfillNotAuthenticatedError}; only a page confirmed signed in is
 *   scraped ({@link domFallback}), giving `page`; anything else, or a scrape
 *   that finds nothing, is {@link BackfillListingError}.
 */
async function settleEndpointListing(
  ctx: BackfillContext,
  queue: PacedQueue,
  provider: string,
  listing: { answered: boolean; error: string },
  discovered: Map<string, DiscoveredThread>,
  extracted: Map<string, BackfillThread>,
  failures: BackfillFailure[],
  urlFor: (id: string) => string,
): Promise<ListingSource> {
  if (discovered.size > 0 || queue.throttleStop) return 'api';
  if (listing.answered) {
    await settleListing(ctx, provider, { kind: 'empty' });
    return 'api';
  }
  const error = queue.outOfTime
    ? 'the listing did not finish within the call timeout'
    : listing.error;
  const login = await ctx.checkLogin().catch((): LoginStatus => ({ status: 'unknown' }));
  ctx.log?.(`[backfill] ${provider} listing failed; login re-check: ${login.status} (${error})`);
  if (login.status === 'not_authenticated') {
    throw new BackfillNotAuthenticatedError(provider, 'failed', login.status);
  }
  if (login.status !== 'authenticated' || queue.outOfTime) {
    throw new BackfillListingError(provider, error, login.status);
  }
  await domFallback(ctx, queue, discovered, extracted, failures, urlFor);
  if (discovered.size === 0) {
    throw new BackfillListingError(
      provider,
      `${error}; the page's sidebar listed nothing either`,
      login.status,
    );
  }
  ctx.log?.(`[backfill] ${provider}: listed ${discovered.size} conversations from the page`);
  return 'page';
}

// ---------------------------------------------------------------------------
// ChatGPT
// ---------------------------------------------------------------------------

/** A listed ChatGPT conversation and every account context that listed it, in listing order. */
interface ChatGptListed extends DiscoveredThread {
  /** Account ids; `undefined` is the header-less `default` context. */
  contexts: (string | undefined)[];
}

/** The `accountContext` spelling of a context. */
function chatGptContextName(context: string | undefined): string {
  return context ?? 'default';
}

function chatGptHeaders(context: string | undefined): Record<string, string> | undefined {
  return context ? { 'ChatGPT-Account-Id': context } : undefined;
}

function chatGptTimeFromListing(val: unknown): string | undefined {
  if (typeof val === 'number' && Number.isFinite(val) && val > 0) {
    return new Date(val > 1e11 ? val : val * 1000).toISOString();
  }
  if (typeof val === 'string' && val.trim()) {
    const d = new Date(val);
    if (!Number.isNaN(d.getTime())) return d.toISOString();
  }
  return undefined;
}

/**
 * The account contexts a ChatGPT listing names, in listing order (§6.6
 * "ChatGPT account context"): the `_account` cookie's account first, then
 * every account of `accounts/check`; `[undefined]` (the header-less
 * `default` context) when none resolves. `noToken` when the session endpoint
 * gave no bearer token, so no listing can be sent.
 */
async function resolveChatGptContexts(
  ctx: Pick<BackfillContext, 'frame'>,
  queue: PacedQueue,
): Promise<{
  noToken: boolean;
  listings: (string | undefined)[];
  /** A log label per context that names no account id. */
  contextLabels: Map<string | undefined, string>;
}> {
  const contextLabels = new Map<string | undefined, string>();
  const cookieAccount = await ctx.frame
    .evaluate(() => {
      const raw = document.cookie.match(/(?:^|;\s*)_account=([^;]+)/)?.[1];
      return raw ? decodeURIComponent(raw).trim() : '';
    })
    .catch(() => '');
  const contexts: string[] = cookieAccount ? [cookieAccount] : [];
  const check = await queue.fetchOne(
    { key: 'accounts/check', url: '/backend-api/accounts/check/v4-2023-04-27' },
    true,
  );
  if (check?.error === NO_SESSION_TOKEN) {
    return { noToken: true, listings: [], contextLabels };
  }
  const accounts = parseJson(check?.text) as
    | { accounts?: Record<string, { account?: { account_id?: string } } | undefined> }
    | undefined;
  for (const [key, entry] of Object.entries(accounts?.accounts ?? {})) {
    const id = entry?.account?.account_id || key;
    if (id && id !== 'default' && !contexts.includes(id)) contexts.push(id);
  }
  const listings: (string | undefined)[] = contexts.length > 0 ? contexts : [undefined];
  listings.forEach((context, i) =>
    contextLabels.set(
      context,
      context === undefined
        ? 'default'
        : context === cookieAccount
          ? 'cookie account'
          : `account ${i + 1}`,
    ),
  );
  return { noToken: false, listings, contextLabels };
}

/**
 * Every conversation of every account context (§6.6 "ChatGPT account
 * context"). ChatGPT scopes a conversation to the personal account or a
 * workspace, named by the `ChatGPT-Account-Id` header, and a read under
 * another context answers 404. So the listing names its contexts
 * explicitly: the `_account` cookie's account first, then every account of
 * `accounts/check`. The header-less listing runs only when none resolves;
 * listing it first claimed every id of the session's default context for
 * "no header", and a header-less read can resolve to a different account.
 */
async function listChatGptConversations(
  ctx: BackfillContext,
  queue: PacedQueue,
): Promise<{
  answered: boolean;
  error: string;
  listed: Map<string, ChatGptListed>;
  /** A log label per context that names no account id. */
  contextLabels: Map<string | undefined, string>;
}> {
  const listed = new Map<string, ChatGptListed>();
  let answered = false;
  let error = 'the conversations endpoint did not answer';

  const resolved = await resolveChatGptContexts(ctx, queue);
  const { listings, contextLabels } = resolved;
  if (resolved.noToken) {
    return {
      answered,
      error: 'no session token could be read from /api/auth/session',
      listed,
      contextLabels,
    };
  }

  const counts = new Map<string | undefined, number>();
  listing: for (const context of listings) {
    for (const archived of [false, true]) {
      for (let offset = 0; offset < 5000; ) {
        const result = await queue.fetchOne(
          {
            key: 'conversations',
            url: `/backend-api/conversations?offset=${offset}&limit=100&order=updated${archived ? '&is_archived=true' : ''}`,
            headers: chatGptHeaders(context),
          },
          true,
        );
        if (result?.text === undefined) {
          if (result) error = result.error ?? `HTTP ${result.status}`;
          if (queue.stopped) break listing;
          break;
        }
        answered = true;
        const data = parseJson(result.text) as
          | {
              items?: Array<{
                id?: string;
                title?: string;
                create_time?: unknown;
                update_time?: unknown;
              }>;
              total?: number;
            }
          | undefined;
        const items = Array.isArray(data?.items) ? data.items : [];
        if (items.length === 0) break;
        for (const item of items) {
          if (!item?.id) continue;
          counts.set(context, (counts.get(context) ?? 0) + 1);
          const known = listed.get(item.id);
          if (known) {
            if (!known.contexts.includes(context)) known.contexts.push(context);
            continue;
          }
          listed.set(item.id, {
            id: item.id,
            title: item.title?.trim() || undefined,
            url: `https://chatgpt.com/c/${item.id}`,
            createdAt: chatGptTimeFromListing(item.create_time),
            updatedAt: chatGptTimeFromListing(item.update_time),
            workspaceId: context,
            contexts: [context],
          });
        }
        offset += items.length;
        if ((typeof data?.total === 'number' && offset >= data.total) || items.length < 100) break;
      }
    }
  }
  // Counts only, never ids (§6.6): enough to tell which context holds what.
  for (const context of listings) {
    ctx.log?.(
      `[backfill] chatgpt context ${contextLabels.get(context)}: listed ${counts.get(context) ?? 0}`,
    );
  }
  return { answered, error, listed, contextLabels };
}

export async function backfillChatGpt(ctx: BackfillContext): Promise<BackfillResult> {
  const queue = new PacedQueue(ctx);
  const listing = await listChatGptConversations(ctx, queue);
  const discovered = new Map<string, DiscoveredThread>(
    [...listing.listed.values()].map(({ contexts: _contexts, ...d }) => [d.id, d]),
  );
  const extracted = new Map<string, BackfillThread>();
  const failures: BackfillFailure[] = [];
  const listingSource = await settleEndpointListing(
    ctx,
    queue,
    'chatgpt',
    listing,
    discovered,
    extracted,
    failures,
    id => `https://chatgpt.com/c/${id}`,
  );

  const targets = [...listing.listed.values()]
    .filter(d => !ctx.skip.has(d.id))
    .slice(0, ctx.maxThreads);
  const detailRequest = (t: ChatGptListed, context: string | undefined): PageFetchRequest => ({
    key: t.id,
    url: `/backend-api/conversation/${encodeURIComponent(t.id)}`,
    headers: chatGptHeaders(context),
  });
  // Each read goes under the first context that listed the conversation.
  const usedContext = new Map<string, string | undefined>(targets.map(t => [t.id, t.contexts[0]]));
  const notFound = new Map<string | undefined, number>();
  const countNotFound = (results: Map<string, PageFetchResult>) => {
    for (const [id, r] of results) {
      if (r.status === 404) {
        const context = usedContext.get(id);
        notFound.set(context, (notFound.get(context) ?? 0) + 1);
      }
    }
  };
  const fetched = await queue.fetch(
    'chatgpt conversations',
    targets.map(t => detailRequest(t, t.contexts[0])),
    true,
  );
  countNotFound(fetched);
  // A 404 is retried once under each other context that listed the same id.
  let pending = targets.filter(t => fetched.get(t.id)?.status === 404);
  for (let alt = 1; pending.length > 0 && !queue.stopped; alt++) {
    const round = pending.filter(t => t.contexts.length > alt);
    if (round.length === 0) break;
    const retried = await queue.fetch(
      'chatgpt conversations (other account context)',
      round.map(t => detailRequest(t, t.contexts[alt])),
      true,
    );
    // Only the reads that were sent change context: after a stop the rest
    // keep the 404 of the context they were read under.
    for (const t of round) if (retried.has(t.id)) usedContext.set(t.id, t.contexts[alt]);
    countNotFound(retried);
    for (const [id, r] of retried) fetched.set(id, r);
    pending = round.filter(t => retried.get(t.id)?.status === 404);
  }
  if (notFound.size > 0) {
    ctx.log?.(
      `[backfill] chatgpt reads answered 404: ${[...notFound]
        .map(([context, n]) => `${listing.contextLabels.get(context) ?? 'default'}=${n}`)
        .join(', ')}`,
    );
  }

  for (const target of targets) {
    const result = fetched.get(target.id);
    if (!result) continue;
    const body = result.text;
    if (body === undefined) {
      failures.push({
        ...fetchFailure(target.id, result),
        accountContext: chatGptContextName(usedContext.get(target.id)),
      });
      continue;
    }
    const detail = parseJson(body) as Record<string, unknown> | undefined;
    if (!body || !detail) continue;
    const { turns, model } = parseChatGptConversation(detail);
    const thread = finishThread(
      {
        id: target.id,
        title:
          (typeof detail.title === 'string' && detail.title.trim()) || target.title || target.id,
        url: target.url || `https://chatgpt.com/c/${target.id}`,
        createdAt: chatGptTimeToIso(detail.create_time) ?? target.createdAt,
        updatedAt: chatGptTimeToIso(detail.update_time) ?? target.updatedAt,
        model,
        workspaceId: usedContext.get(target.id),
        source: capture('chatgpt', CHATGPT_SOURCE_SCHEMA, body),
      },
      turns,
    );
    if (thread) extracted.set(target.id, thread);
  }
  return backfillResult(
    queue,
    queue.sessionEmail,
    [...discovered.values()],
    [...extracted.values()],
    failures,
    deferredIds(
      ctx,
      queue,
      discovered.keys(),
      settledIds(fetched.keys(), extracted.keys(), failures),
    ),
    listingSource,
  );
}

// ---------------------------------------------------------------------------
// Claude
// ---------------------------------------------------------------------------

/** The account email and every conversation of every organization. */
async function listClaudeConversations(queue: PacedQueue): Promise<{
  email?: string;
  /** The organizations endpoint returned a list (possibly empty). */
  answered: boolean;
  error: string;
  discovered: Array<DiscoveredThread & { model?: string }>;
  /** The signed-in account's `account.uuid`, when bootstrap gave one. */
  userId?: string;
  /** Organization uuids, in the order listed. */
  orgs: string[];
  /** Every organization's `chat_conversations` request answered with a list. */
  allOrgsAnswered: boolean;
}> {
  const discovered: Array<DiscoveredThread & { model?: string }> = [];
  const seen = new Set<string>();
  let error = 'the organizations endpoint did not answer';
  const boot = parseJson(
    (await queue.fetchOne({ key: 'bootstrap', url: '/api/bootstrap' }))?.text,
  ) as { account?: { email_address?: string; uuid?: string } } | undefined;
  const email = boot?.account?.email_address;
  const userId = typeof boot?.account?.uuid === 'string' ? boot.account.uuid : undefined;
  const orgIds: string[] = [];
  let allOrgsAnswered = true;
  const orgsResult = await queue.fetchOne({ key: 'organizations', url: '/api/organizations' });
  if (orgsResult && orgsResult.text === undefined) {
    error = orgsResult.error ?? `HTTP ${orgsResult.status}`;
  }
  const orgs = parseJson(orgsResult?.text);
  const answered = Array.isArray(orgs);
  for (const org of Array.isArray(orgs) ? (orgs as Array<{ uuid?: string }>) : []) {
    if (!org?.uuid) continue;
    if (!orgIds.includes(org.uuid)) orgIds.push(org.uuid);
    if (queue.stopped) {
      allOrgsAnswered = false;
      continue;
    }
    const list = parseJson(
      (
        await queue.fetchOne({
          key: 'chat_conversations',
          url: `/api/organizations/${encodeURIComponent(org.uuid)}/chat_conversations`,
        })
      )?.text,
    );
    if (!Array.isArray(list)) {
      allOrgsAnswered = false;
      continue;
    }
    for (const c of list as Array<Record<string, string | undefined>>) {
      if (!c?.uuid || seen.has(c.uuid)) continue;
      seen.add(c.uuid);
      discovered.push({
        id: c.uuid,
        title: (c.name || c.summary || '').trim() || undefined,
        url: `https://claude.ai/chat/${c.uuid}`,
        createdAt: c.created_at,
        updatedAt: c.updated_at,
        model: c.model,
        workspaceId: org.uuid,
      });
    }
  }
  return {
    email,
    answered,
    error,
    discovered,
    userId,
    orgs: orgIds,
    allOrgsAnswered: answered && allOrgsAnswered,
  };
}

export async function backfillClaude(ctx: BackfillContext): Promise<BackfillResult> {
  const queue = new PacedQueue(ctx);
  const listing = await listClaudeConversations(queue);
  const discovered = new Map<string, DiscoveredThread>(listing.discovered.map(d => [d.id, d]));
  const extracted = new Map<string, BackfillThread>();
  const failures: BackfillFailure[] = [];
  const listingSource = await settleEndpointListing(
    ctx,
    queue,
    'claude',
    listing,
    discovered,
    extracted,
    failures,
    id => `https://claude.ai/chat/${id}`,
  );
  const targets = listing.discovered.filter(d => !ctx.skip.has(d.id)).slice(0, ctx.maxThreads);
  const base = (t: DiscoveredThread) =>
    `/api/organizations/${encodeURIComponent(t.workspaceId ?? '')}/chat_conversations/${encodeURIComponent(t.id)}`;
  const fetched = await queue.fetch(
    'claude conversations',
    targets.map(t => ({
      key: t.id,
      url: `${base(t)}?tree=True&rendering_mode=messages&render_all_tools=true`,
    })),
  );
  // Some conversation kinds reject the rendering options; retry those plainly.
  const retry = targets.filter(t => {
    const r = fetched.get(t.id);
    return r !== undefined && r.text === undefined;
  });
  if (retry.length > 0 && !queue.stopped) {
    const plain = await queue.fetch(
      'claude conversations (plain)',
      retry.map(t => ({ key: t.id, url: base(t) })),
    );
    for (const [key, result] of plain) if (result.text !== undefined) fetched.set(key, result);
  }
  for (const target of targets) {
    const result = fetched.get(target.id);
    if (!result) continue;
    const body = result.text;
    if (body === undefined) {
      failures.push(fetchFailure(target.id, result));
      continue;
    }
    const detail = parseJson(body) as Record<string, unknown> | undefined;
    if (!body || !detail) continue;
    const { turns, model } = parseClaudeConversation(detail);
    const listed = listing.discovered.find(d => d.id === target.id);
    const thread = finishThread(
      {
        id: target.id,
        title: (typeof detail.name === 'string' && detail.name.trim()) || target.title || target.id,
        url: target.url || `https://claude.ai/chat/${target.id}`,
        createdAt: (detail.created_at as string | undefined) || target.createdAt,
        updatedAt: (detail.updated_at as string | undefined) || target.updatedAt,
        model: model ?? listed?.model,
        workspaceId: target.workspaceId,
        source: capture('claude', CLAUDE_SOURCE_SCHEMA, body),
      },
      turns,
    );
    if (thread) extracted.set(target.id, thread);
  }
  return backfillResult(
    queue,
    listing.email,
    [...discovered.values()],
    [...extracted.values()],
    failures,
    deferredIds(
      ctx,
      queue,
      discovered.keys(),
      settledIds(fetched.keys(), extracted.keys(), failures),
    ),
    listingSource,
  );
}

// ---------------------------------------------------------------------------
// Grok
// ---------------------------------------------------------------------------

/** Every conversation of the account, and whether the endpoint answered. */
async function listGrokConversations(
  queue: PacedQueue,
  maxItems: number,
): Promise<{ answered: boolean; error: string; discovered: DiscoveredThread[] }> {
  const discovered: DiscoveredThread[] = [];
  const seen = new Set<string>();
  let answered = false;
  let error = 'the conversations endpoint did not answer';
  let pageToken: string | undefined;
  for (let page = 0; page < 25 && discovered.length < maxItems; page++) {
    const result = await queue.fetchOne({
      key: 'conversations',
      url: pageToken
        ? `/rest/app-chat/conversations?pageSize=100&pageToken=${encodeURIComponent(pageToken)}`
        : '/rest/app-chat/conversations?pageSize=100',
    });
    if (result?.text === undefined) {
      if (result) error = result.error ?? `HTTP ${result.status}`;
      break;
    }
    answered = true;
    const data = parseJson(result.text) as
      | { conversations?: Array<Record<string, string | undefined>>; nextPageToken?: string }
      | undefined;
    const list = Array.isArray(data?.conversations) ? data.conversations : [];
    if (list.length === 0) break;
    for (const c of list) {
      const id = c?.conversationId || c?.id;
      if (!id || seen.has(id)) continue;
      seen.add(id);
      discovered.push({
        id,
        title: (c.title || '').trim() || undefined,
        url: `https://grok.com/chat/${id}`,
        createdAt: c.createTime,
        updatedAt: c.modifyTime,
      });
    }
    if (!data?.nextPageToken) break;
    pageToken = data.nextPageToken;
  }
  return { answered, error, discovered };
}

export async function backfillGrok(ctx: BackfillContext): Promise<BackfillResult> {
  const queue = new PacedQueue(ctx);
  const listing = await listGrokConversations(queue, ctx.maxThreads);
  const discovered = new Map(listing.discovered.map(d => [d.id, d]));
  const extracted = new Map<string, BackfillThread>();
  const failures: BackfillFailure[] = [];
  const listingSource = await settleEndpointListing(
    ctx,
    queue,
    'grok',
    listing,
    discovered,
    extracted,
    failures,
    id => `https://grok.com/chat/${id}`,
  );
  const targets = listing.discovered.filter(d => !ctx.skip.has(d.id)).slice(0, ctx.maxThreads);
  const path = (id: string) => `/rest/app-chat/conversations/${encodeURIComponent(id)}`;
  const nodes = await queue.fetch(
    'grok response trees',
    targets.map(t => ({ key: t.id, url: `${path(t.id)}/response-node?includeThreads=true` })),
  );
  // Conversations whose reads finished (failed, read, or with nothing to load).
  const settled = new Set<string>();
  const loadable = targets.filter(t => nodes.get(t.id)?.text !== undefined);
  for (const t of targets) {
    const node = nodes.get(t.id);
    if (node && node.text === undefined) {
      failures.push(fetchFailure(t.id, node));
      settled.add(t.id);
    }
  }
  const responseRequests = loadable.flatMap(t => {
    const node = parseJson(nodes.get(t.id)?.text) as
      | { responseNodes?: Array<{ responseId?: string }> }
      | undefined;
    const responseIds = (node?.responseNodes ?? []).map(n => n.responseId).filter(Boolean);
    if (responseIds.length === 0) settled.add(t.id);
    return responseIds.length
      ? [
          {
            key: t.id,
            url: `${path(t.id)}/load-responses`,
            method: 'POST' as const,
            jsonBody: JSON.stringify({ responseIds }),
          },
        ]
      : [];
  });
  const responses = await queue.fetch('grok responses', responseRequests);
  for (const target of loadable) {
    const nodeBody = nodes.get(target.id)?.text;
    const responsesResult = responses.get(target.id);
    if (responsesResult) settled.add(target.id);
    const responsesBody = responsesResult?.text;
    const node = parseJson(nodeBody);
    const loaded = parseJson(responsesBody);
    if (responsesResult && responsesBody === undefined) {
      failures.push(fetchFailure(target.id, responsesResult));
    }
    if (!nodeBody || !responsesBody || node === undefined || loaded === undefined) continue;
    const { turns, model } = parseGrokConversation(loaded, node);
    const thread = finishThread(
      {
        id: target.id,
        title: target.title || target.id,
        url: target.url || `https://grok.com/chat/${target.id}`,
        createdAt: target.createdAt,
        updatedAt: target.updatedAt,
        model,
        // Both bodies verbatim, wrapped in one JSON object.
        source: capture(
          'grok',
          GROK_SOURCE_SCHEMA,
          `{"responseNode":${nodeBody},"loadResponses":${responsesBody}}`,
        ),
      },
      turns,
    );
    if (thread) extracted.set(target.id, thread);
  }
  for (const id of extracted.keys()) settled.add(id);
  return backfillResult(
    queue,
    undefined,
    [...discovered.values()],
    [...extracted.values()],
    failures,
    deferredIds(ctx, queue, discovered.keys(), settled),
    listingSource,
  );
}

// ---------------------------------------------------------------------------
// Gemini (and any other provider, through the page)
// ---------------------------------------------------------------------------

/**
 * Gemini: list through the sidebar and `MaZiqc` (the adapter merges both),
 * read each conversation through `hNvQHb`, and fall back to the rendered page
 * when the RPC yields nothing. Other providers use the page path only.
 *
 * Conversations start at least the spacing apart (§6.6); the RPCs are not
 * retried through the queue, because a conversation the RPC cannot read is
 * read from the rendered page instead.
 *
 * A listing that throws or returns nothing is settled by
 * {@link settleListing}: a signed-out Gemini page has an empty sidebar and
 * may even answer `MaZiqc` with no rows, so an empty listing is an empty
 * account only after the login check confirms a signed-in page.
 */
export async function backfillThroughPage(
  ctx: BackfillContext,
  provider: string,
): Promise<BackfillResult> {
  const queue = new PacedQueue(ctx);
  // A holder rather than a `let`: TypeScript does not see assignments made
  // inside the callback and would narrow a `let` to `undefined` here.
  const listingFailure: { error?: string } = {};
  const listed = await ctx.adapter
    .listThreads(ctx.frame, { limit: ctx.maxThreads })
    .catch((e: unknown): ChatSummary[] => {
      listingFailure.error = errorMessage(e);
      return [];
    });
  if (listed.length === 0) {
    await settleListing(
      ctx,
      provider,
      listingFailure.error === undefined
        ? { kind: 'empty' }
        : { kind: 'failed', error: listingFailure.error },
    );
  }
  const failures: BackfillFailure[] = [];
  const discovered: DiscoveredThread[] = listed.map(t => ({
    id: t.id,
    title: t.title,
    url: t.url,
    updatedAt: t.updatedAt ? t.updatedAt.toISOString() : undefined,
  }));
  // With no provider times at all, keep the sidebar's recency order (newest
  // first) as approximate times one second apart below the sync time, flagged
  // so the store never lets them overwrite real times.
  const approximateTimes = applySidebarRankTimes(discovered, new Date());
  const isGemini = provider === 'gemini';
  const targets = discovered.filter(t => !ctx.skip.has(t.id)).slice(0, ctx.maxThreads);
  const threads: BackfillThread[] = [];
  const settled = new Set<string>();

  for (const [i, target] of targets.entries()) {
    if (!(await queue.space())) break;
    settled.add(target.id);
    try {
      let turns: NormalizedTurn[] = [];
      let model: string | undefined;
      let source: ChatSourceCapture | undefined;
      let exchangeTimes: (Date | undefined)[] = [];
      if (isGemini) {
        const pages = await fetchGeminiConversationPages(ctx.frame, target.id).catch(() => []);
        exchangeTimes = exchangeTimesFromPages(pages);
        const parsed = parseGeminiConversationTurns(pages);
        if (parsed.turns.length > 0) {
          ({ turns, model } = parsed);
          source = capture(
            'gemini',
            GEMINI_SOURCE_SCHEMA,
            JSON.stringify({ rpc: 'hNvQHb', pages }),
          );
        }
      }
      if (turns.length === 0) {
        await ctx.adapter.openConversation(ctx.frame, target.id);
        if (!isGemini) {
          await ctx.page.waitForLoadState('networkidle', { timeout: 2500 }).catch(() => undefined);
        }
        turns =
          ctx.adapter instanceof GeminiAdapter
            ? await ctx.adapter.extractConversationTurns(ctx.frame)
            : markdownToTurns(await ctx.adapter.extractConversationMarkdown(ctx.frame));
        // Page-scraped Gemini turns get the RPC's exchange times when the
        // shapes line up (one user prompt and one reply per exchange).
        assignExchangeTimesToTurns(
          turns.map(t => t.role),
          exchangeTimes,
        )?.forEach((ts, k) => {
          if (ts) turns[k].timestamp = ts;
        });
      }
      if (turns.length === 0) continue;

      let title = target.title;
      if (!title) {
        const pageTitle = await ctx.frame.title().catch(() => '');
        title =
          pageTitle.replace(/\s*[|\-–]\s*(ChatGPT|Gemini|Claude|Grok).*$/i, '').trim() || undefined;
      }
      // The oldest exchange is the creation time; the newest may be newer
      // than the listing's last-activity time.
      const known = exchangeTimes.filter((d): d is Date => d !== undefined);
      let createdAt: string | undefined;
      let updatedAt = target.updatedAt;
      if (known.length > 0) {
        createdAt = new Date(Math.min(...known.map(d => d.getTime()))).toISOString();
        const newest = new Date(Math.max(...known.map(d => d.getTime()))).toISOString();
        if (approximateTimes || !updatedAt || newest > updatedAt) updatedAt = newest;
      }
      const thread = finishThread(
        {
          id: target.id,
          title: title || target.id,
          url: target.url || ctx.frame.url(),
          createdAt,
          updatedAt,
          timestampSource: approximateTimes && !createdAt ? 'sidebar_rank' : undefined,
          model,
          source,
        },
        turns,
      );
      if (thread) threads.push(thread);
    } catch (e) {
      // Continue with the next conversation; the CLI reports the sweep as partial.
      failures.push({ id: target.id, status: 0, error: errorMessage(e) });
    }
    if ((i + 1) % 10 === 0 || i + 1 === targets.length) {
      ctx.log?.(`[backfill] ${provider} conversations: ${i + 1}/${targets.length}`);
    }
  }
  return backfillResult(
    queue,
    undefined,
    discovered,
    threads,
    failures,
    deferredIds(
      ctx,
      queue,
      discovered.map(d => d.id),
      settled,
    ),
    // Gemini lists through its own RPC (merged with the sidebar); any other
    // provider on this path lists from the page only.
    isGemini ? 'api' : 'page',
  );
}

// ---------------------------------------------------------------------------
// Per-conversation sync: `listConversationEnvelopes` and `fetchConversations`
// (`specs/Chat-History-Sync-State.md` §5, §5.7)
// ---------------------------------------------------------------------------

/** One conversation of a listing page, as the CLI stores its envelope (§4.2). */
export interface EnvelopeItem {
  id: string;
  title?: string;
  model?: string;
  /** The provider's creation time (ISO 8601), when the listing gives one. */
  createdAt?: string;
  /**
   * The provider's last-update time (ISO 8601). Only a time the provider
   * reported: never a time synthesized from the sidebar order (§5.6.1).
   */
  updatedAt?: string;
  /** Whether the item came from the archived listing (ChatGPT). */
  archived: boolean;
  /** The context that listed it: a ChatGPT account id or `default`, a Claude organization uuid. */
  accountContext: string;
}

/** One `listConversationEnvelopes` answer: one page of one listing (§5.7). */
export interface EnvelopePage {
  accountEmail?: string;
  /** ChatGPT `user.id`, Claude `account.uuid` (§4.1). */
  providerUserId?: string;
  /** The ordered account contexts to list; only on the first call of a sweep. */
  contexts?: string[];
  items: EnvelopeItem[];
  /** Opaque to the CLI: the next page's request (absent at the end, or at a page cap). */
  nextPageCursor?: string;
  /** The listing reached the end of its index (§5.4). */
  end: boolean;
  /** The provider's count of the listing, when it reports one. */
  total?: number;
  listingSource: ListingSource;
  throttleStop?: ThrottleStop;
}

/** What one `listConversationEnvelopes` request asks for. */
export interface EnvelopePageRequest {
  /** Absent on the first call, which resolves the contexts and lists the first. */
  context?: string;
  /** ChatGPT: the archived listing (`is_archived=true`). */
  archived?: boolean;
  /** The previous page's `nextPageCursor`; absent for a listing's first page. */
  pageCursor?: string;
}

/** Why a read failed (§4.2 `last_error_kind`). */
export type ReadFailureKind =
  | 'not-found'
  | 'forbidden'
  | 'client'
  | 'server'
  | 'network'
  | 'parse'
  | 'page-only';

/** A conversation `fetchConversations` could not read through the provider's endpoint. */
export interface ReadFailure {
  id: string;
  /** HTTP status of the last attempt (0 when the request never completed). */
  status: number;
  kind: ReadFailureKind;
  error?: string;
  /** The context of the last attempt. */
  accountContext?: string;
}

/** One conversation `fetchConversations` reads. */
export interface FetchItem {
  id: string;
  /** The context to read under (`default` when absent). */
  accountContext?: string;
  /** Contexts to retry under, in order, when the read answers 404 (ChatGPT). */
  otherContexts?: string[];
}

/** One `fetchConversations` answer (§5.7). */
export interface FetchResult {
  threads: BackfillThread[];
  /** Reads that succeeded with zero turns. */
  empty: Array<{ id: string; accountContext?: string }>;
  failures: ReadFailure[];
  /** Ids not read because the session stopped (throttled, or out of time). */
  deferred: string[];
  throttleStop?: ThrottleStop;
  listingSource: ListingSource;
}

/** The {@link ReadFailureKind} of a failed request's HTTP status. */
export function readFailureKind(status: number): ReadFailureKind {
  if (status === 404) return 'not-found';
  if (status === 403) return 'forbidden';
  if (status >= 400 && status < 500) return 'client';
  if (status >= 500) return 'server';
  return 'network';
}

/** Conversations a sync listing may return; far above any account (no read-limit cut, §5.6). */
const SYNC_LISTING_LIMIT = 100_000;
/** ChatGPT offset cap per listing (§5.4: hitting it is not complete). */
const CHATGPT_OFFSET_CAP = 5000;
/** Grok pages per listing (§5.4: hitting the cap is not complete). */
const GROK_PAGE_CAP = 25;

/**
 * The state of one host session of a sweep (§5 "One host per sweep"): the
 * page, one {@link PacedQueue} whose spacing and 429 state carry across the
 * session's requests, and whether the listing came from the page. The
 * automation host keeps one per `(provider, profile)`.
 */
export class SyncSession {
  readonly queue: PacedQueue;
  /** `page` once a first listing fell back to the sidebar; reads then go through the page. */
  listingSource: ListingSource = 'api';
  /** Login-check email (Gemini, Grok), set by the host. */
  loginEmail?: string;
  /** Pages of the current Grok listing. */
  private grokPages = 0;

  constructor(
    readonly ctx: BackfillContext,
    readonly provider: string,
  ) {
    this.queue = new PacedQueue(ctx);
  }

  /** Start one request: its own time budget, and the CLI's `throttledEarlier`. */
  beginRequest(opts: { deadlineMs?: number; throttledEarlier?: boolean }): void {
    this.ctx.deadlineMs = opts.deadlineMs;
    this.queue.beginRequest(opts.throttledEarlier === true);
  }

  /** @internal Grok page counting (reset by a listing's first page). */
  countGrokPage(first: boolean): number {
    if (first) this.grokPages = 0;
    return ++this.grokPages;
  }
}

/** The ChatGPT header context of a context name (`default` sends no header). */
function chatGptHeaderContext(name: string | undefined): string | undefined {
  return name === undefined || name === 'default' ? undefined : name;
}

/** A page that says only that the session is throttle-stopped. */
function throttledPage(s: SyncSession, contexts?: string[]): EnvelopePage {
  return {
    contexts,
    items: [],
    end: false,
    listingSource: s.listingSource,
    throttleStop: s.queue.throttleStop,
  };
}

/**
 * A failed first listing of a sweep (§6.6 "Page-scraped fallback is
 * `partial`" of the domain spec): the login is checked again; a signed-out
 * page is {@link BackfillNotAuthenticatedError}; only a page confirmed signed
 * in is listed from its sidebar, which puts the session in page mode.
 */
async function settleFirstListingFailure(s: SyncSession, error: string): Promise<EnvelopePage> {
  const provider = s.provider;
  if (s.queue.outOfTime) {
    throw new BackfillListingError(
      provider,
      'the listing did not finish within the call timeout',
      'unknown',
    );
  }
  const login = await s.ctx.checkLogin().catch((): LoginStatus => ({ status: 'unknown' }));
  s.ctx.log?.(`[sync] ${provider} listing failed; login re-check: ${login.status} (${error})`);
  if (login.status === 'not_authenticated') {
    throw new BackfillNotAuthenticatedError(provider, 'failed', login.status);
  }
  if (login.status !== 'authenticated') {
    throw new BackfillListingError(provider, error, login.status);
  }
  const listed = await s.ctx.adapter
    .listThreads(s.ctx.frame, { limit: SYNC_LISTING_LIMIT })
    .catch((): ChatSummary[] => []);
  if (listed.length === 0) {
    throw new BackfillListingError(
      provider,
      `${error}; the page's sidebar listed nothing either`,
      login.status,
    );
  }
  s.listingSource = 'page';
  s.ctx.log?.(`[sync] ${provider}: listed ${listed.length} conversations from the page`);
  return {
    contexts: ['default'],
    items: listed.map(t => ({
      id: t.id,
      title: t.title?.trim() || undefined,
      archived: false,
      accountContext: 'default',
    })),
    end: true,
    total: listed.length,
    listingSource: 'page',
  };
}

/** The error text of a listing request that gave no usable body. */
function listingError(result: PageFetchResult | undefined, fallback: string): string {
  if (!result) return fallback;
  return result.error ?? (result.text === undefined ? `HTTP ${result.status}` : fallback);
}

async function chatGptEnvelopePage(
  s: SyncSession,
  req: EnvelopePageRequest,
): Promise<EnvelopePage> {
  const first = req.context === undefined;
  let contexts: string[] | undefined;
  let context = chatGptHeaderContext(req.context);
  let contextName = req.context ?? 'default';
  if (first) {
    const resolved = await resolveChatGptContexts(s.ctx, s.queue);
    if (resolved.noToken) {
      return settleFirstListingFailure(s, 'no session token could be read from /api/auth/session');
    }
    contexts = resolved.listings.map(chatGptContextName);
    if (s.queue.throttleStop) return throttledPage(s, contexts);
    context = resolved.listings[0];
    contextName = contexts[0];
  }
  const archived = !first && req.archived === true;
  const offset = first ? 0 : Number(req.pageCursor ?? '0');
  const result = await s.queue.fetchOne(
    {
      key: 'conversations',
      url: `/backend-api/conversations?offset=${offset}&limit=100&order=updated${archived ? '&is_archived=true' : ''}`,
      headers: chatGptHeaders(context),
    },
    true,
  );
  const identity = {
    accountEmail: s.queue.sessionEmail,
    providerUserId: s.queue.sessionUserId,
    contexts,
  };
  const data = parseJson(result?.text) as
    | {
        items?: Array<{
          id?: string;
          title?: string;
          create_time?: unknown;
          update_time?: unknown;
        }>;
        total?: unknown;
      }
    | undefined;
  if (!result || result.text === undefined || !data || !Array.isArray(data.items)) {
    if (s.queue.throttleStop) return { ...throttledPage(s), ...identity };
    const error = listingError(
      result,
      'the conversations endpoint answered with an unreadable body',
    );
    // Only a sweep's first request may fall back to the page; a later page
    // that fails ends the listing as an error (the CLI keeps what it stored).
    if (first) {
      return {
        ...(await settleFirstListingFailure(s, error)),
        accountEmail: identity.accountEmail,
        providerUserId: identity.providerUserId,
      };
    }
    throw new BackfillListingError('chatgpt', error, 'unknown');
  }
  const items: EnvelopeItem[] = [];
  for (const item of data.items) {
    if (!item?.id) continue;
    items.push({
      id: item.id,
      title: item.title?.trim() || undefined,
      createdAt: chatGptTimeFromListing(item.create_time),
      updatedAt: chatGptTimeFromListing(item.update_time),
      archived,
      accountContext: contextName,
    });
  }
  if (first && items.length === 0) await settleListing(s.ctx, 'chatgpt', { kind: 'empty' });
  const total =
    typeof data.total === 'number' && Number.isFinite(data.total) ? data.total : undefined;
  // A short page is not the end (the page size is the server's); only an
  // empty page, `total`, or a page holding nothing past the overlap item is.
  const end =
    data.items.length === 0 ||
    (total !== undefined && offset + data.items.length >= total) ||
    (offset > 0 && data.items.length <= 1);
  // The next page starts one item back, so it overlaps this page by its last
  // item (§5.3: a page that does not hold it shows the listing shifted).
  const nextOffset = Math.max(offset + data.items.length - 1, offset + 1);
  return {
    ...identity,
    items,
    nextPageCursor: !end && nextOffset < CHATGPT_OFFSET_CAP ? String(nextOffset) : undefined,
    end,
    total,
    listingSource: 'api',
  };
}

async function claudeEnvelopePage(s: SyncSession): Promise<EnvelopePage> {
  const listing = await listClaudeConversations(s.queue);
  const items: EnvelopeItem[] = listing.discovered.map(d => ({
    id: d.id,
    title: d.title,
    model: d.model || undefined,
    createdAt: d.createdAt,
    updatedAt: d.updatedAt,
    archived: false,
    accountContext: d.workspaceId ?? 'default',
  }));
  const identity = {
    accountEmail: listing.email,
    providerUserId: listing.userId,
    contexts: listing.orgs,
  };
  if (s.queue.throttleStop) {
    return {
      ...identity,
      items,
      end: false,
      listingSource: 'api',
      throttleStop: s.queue.throttleStop,
    };
  }
  if (!listing.answered) {
    return {
      ...(await settleFirstListingFailure(s, listing.error)),
      accountEmail: listing.email,
      providerUserId: listing.userId,
    };
  }
  if (items.length === 0 && listing.allOrgsAnswered) {
    await settleListing(s.ctx, 'claude', { kind: 'empty' });
  }
  return {
    ...identity,
    items,
    end: listing.allOrgsAnswered,
    total: items.length,
    listingSource: 'api',
  };
}

async function grokEnvelopePage(s: SyncSession, req: EnvelopePageRequest): Promise<EnvelopePage> {
  const first = req.pageCursor === undefined;
  const contexts = req.context === undefined ? ['default'] : undefined;
  const page = s.countGrokPage(first);
  if (page > GROK_PAGE_CAP) return { contexts, items: [], end: false, listingSource: 'api' };
  const result = await s.queue.fetchOne({
    key: 'conversations',
    url: first
      ? '/rest/app-chat/conversations?pageSize=100'
      : `/rest/app-chat/conversations?pageSize=100&pageToken=${encodeURIComponent(req.pageCursor ?? '')}`,
  });
  const data = parseJson(result?.text) as
    | { conversations?: Array<Record<string, string | undefined>>; nextPageToken?: string }
    | undefined;
  if (!result || result.text === undefined || !data || typeof data !== 'object') {
    if (s.queue.throttleStop) return { ...throttledPage(s, contexts), accountEmail: s.loginEmail };
    const error = listingError(
      result,
      'the conversations endpoint answered with an unreadable body',
    );
    if (first && req.context === undefined) {
      return { ...(await settleFirstListingFailure(s, error)), accountEmail: s.loginEmail };
    }
    throw new BackfillListingError('grok', error, 'unknown');
  }
  const list = Array.isArray(data.conversations) ? data.conversations : [];
  const items: EnvelopeItem[] = [];
  for (const c of list) {
    const id = c?.conversationId || c?.id;
    if (!id) continue;
    items.push({
      id,
      title: (c.title || '').trim() || undefined,
      createdAt: c.createTime,
      updatedAt: c.modifyTime,
      archived: false,
      accountContext: 'default',
    });
  }
  if (first && items.length === 0) await settleListing(s.ctx, 'grok', { kind: 'empty' });
  const token =
    typeof data.nextPageToken === 'string' && data.nextPageToken ? data.nextPageToken : undefined;
  const end = !token || list.length === 0;
  return {
    accountEmail: s.loginEmail,
    contexts,
    items,
    nextPageCursor: !end && page < GROK_PAGE_CAP ? token : undefined,
    end,
    listingSource: 'api',
  };
}

async function geminiEnvelopePage(s: SyncSession): Promise<EnvelopePage> {
  const adapter = s.ctx.adapter;
  const failure: { error?: string } = {};
  const listed =
    adapter instanceof GeminiAdapter
      ? await adapter
          .listThreadsWithListing(s.ctx.frame, { limit: SYNC_LISTING_LIMIT })
          .catch((e: unknown) => {
            failure.error = errorMessage(e);
            return undefined;
          })
      : undefined;
  const threads = listed?.threads ?? [];
  if (threads.length === 0) {
    await settleListing(
      s.ctx,
      'gemini',
      failure.error === undefined && listed !== undefined
        ? { kind: 'empty' }
        : { kind: 'failed', error: failure.error ?? 'the listing did not run' },
    );
  }
  return {
    accountEmail: s.loginEmail,
    contexts: ['default'],
    items: threads.map(t => ({
      id: t.id,
      title: t.title?.trim() || undefined,
      // Only `MaZiqc` times: the sidebar has none (§5.6.1).
      updatedAt: t.updatedAt ? t.updatedAt.toISOString() : undefined,
      archived: false,
      accountContext: 'default',
    })),
    // Complete only when `MaZiqc` answered and was followed to its end; a
    // sidebar-only listing never is (§5.4).
    end: listed !== undefined && listed.listing.answered && listed.listing.complete,
    total: threads.length,
    listingSource: 'api',
  };
}

/**
 * Answer one `listConversationEnvelopes` request: one page of one listing.
 * The CLI decides the early stop; nothing here knows the stored state.
 */
export async function listEnvelopePage(
  s: SyncSession,
  req: EnvelopePageRequest,
): Promise<EnvelopePage> {
  if (s.queue.throttleStop) {
    return throttledPage(s, req.context === undefined ? [] : undefined);
  }
  switch (s.provider) {
    case 'chatgpt':
      return chatGptEnvelopePage(s, req);
    case 'claude':
      return claudeEnvelopePage(s);
    case 'grok':
      return grokEnvelopePage(s, req);
    default:
      return geminiEnvelopePage(s);
  }
}

/** What one read came to. */
type ReadOutcome =
  | { kind: 'thread'; thread: BackfillThread; pageOnly?: ReadFailure }
  | { kind: 'empty'; accountContext?: string }
  | { kind: 'failure'; failure: ReadFailure }
  | { kind: 'deferred' };

/**
 * A request that gave no body: deferred when it was refused by the throttle
 * stop it caused (the row stays as it was, §5.5), else a failure.
 */
function failedRead(
  s: SyncSession,
  id: string,
  result: PageFetchResult,
  accountContext?: string,
): ReadOutcome {
  if (s.queue.throttleStop && (result.status === 429 || result.status === 403)) {
    return { kind: 'deferred' };
  }
  return {
    kind: 'failure',
    failure: {
      id,
      status: result.status,
      kind: readFailureKind(result.status),
      error: result.error ?? `HTTP ${result.status}`,
      accountContext,
    },
  };
}

function parseFailure(id: string, status: number, accountContext?: string): ReadOutcome {
  return {
    kind: 'failure',
    failure: {
      id,
      status,
      kind: 'parse',
      error: 'the conversation body does not parse',
      accountContext,
    },
  };
}

/** A read's thread, or `empty` for zero turns. */
function threadOrEmpty(
  base: Omit<BackfillThread, 'turns' | 'markdown'>,
  turns: readonly NormalizedTurn[],
): ReadOutcome {
  const thread = finishThread(base, turns);
  return thread
    ? { kind: 'thread', thread }
    : { kind: 'empty', accountContext: base.accountContext };
}

async function readChatGpt(s: SyncSession, item: FetchItem): Promise<ReadOutcome> {
  const contexts = [item.accountContext ?? 'default'];
  for (const c of item.otherContexts ?? []) if (!contexts.includes(c)) contexts.push(c);
  const request = (context: string): PageFetchRequest => ({
    key: item.id,
    url: `/backend-api/conversation/${encodeURIComponent(item.id)}`,
    headers: chatGptHeaders(chatGptHeaderContext(context)),
  });
  let used = contexts[0];
  let result = await s.queue.fetchOne(request(used), true);
  if (!result) return { kind: 'deferred' };
  // A 404 is retried once under each other context that listed the id.
  for (let i = 1; result.status === 404 && i < contexts.length; i++) {
    const retried = await s.queue.fetchOne(request(contexts[i]), true);
    if (!retried) break;
    used = contexts[i];
    result = retried;
  }
  if (result.text === undefined) return failedRead(s, item.id, result, used);
  const detail = parseJson(result.text) as Record<string, unknown> | undefined;
  if (!detail || typeof detail !== 'object') return parseFailure(item.id, result.status, used);
  const { turns, model } = parseChatGptConversation(detail);
  return threadOrEmpty(
    {
      id: item.id,
      title: (typeof detail.title === 'string' && detail.title.trim()) || '',
      url: `https://chatgpt.com/c/${item.id}`,
      createdAt: chatGptTimeToIso(detail.create_time),
      updatedAt: chatGptTimeToIso(detail.update_time),
      model,
      workspaceId: chatGptHeaderContext(used),
      accountContext: used,
      source: capture('chatgpt', CHATGPT_SOURCE_SCHEMA, result.text),
    },
    turns,
  );
}

async function readClaude(s: SyncSession, item: FetchItem): Promise<ReadOutcome> {
  const org = item.accountContext ?? '';
  const base = `/api/organizations/${encodeURIComponent(org)}/chat_conversations/${encodeURIComponent(item.id)}`;
  const rich = await s.queue.fetchOne({
    key: item.id,
    url: `${base}?tree=True&rendering_mode=messages&render_all_tools=true`,
  });
  if (!rich) return { kind: 'deferred' };
  let result = rich;
  // Some conversation kinds reject the rendering options; retry those plainly.
  if (rich.text === undefined && !s.queue.stopped) {
    const plain = await s.queue.fetchOne({ key: item.id, url: base });
    if (plain?.text !== undefined) result = plain;
  }
  if (result.text === undefined) return failedRead(s, item.id, result, org);
  const detail = parseJson(result.text) as Record<string, unknown> | undefined;
  if (!detail || typeof detail !== 'object') return parseFailure(item.id, result.status, org);
  const { turns, model } = parseClaudeConversation(detail);
  return threadOrEmpty(
    {
      id: item.id,
      title: (typeof detail.name === 'string' && detail.name.trim()) || '',
      url: `https://claude.ai/chat/${item.id}`,
      createdAt: typeof detail.created_at === 'string' ? detail.created_at : undefined,
      updatedAt: typeof detail.updated_at === 'string' ? detail.updated_at : undefined,
      model,
      workspaceId: org || undefined,
      accountContext: org || undefined,
      source: capture('claude', CLAUDE_SOURCE_SCHEMA, result.text),
    },
    turns,
  );
}

async function readGrok(s: SyncSession, item: FetchItem): Promise<ReadOutcome> {
  const path = `/rest/app-chat/conversations/${encodeURIComponent(item.id)}`;
  const node = await s.queue.fetchOne({
    key: item.id,
    url: `${path}/response-node?includeThreads=true`,
  });
  if (!node) return { kind: 'deferred' };
  if (node.text === undefined) return failedRead(s, item.id, node);
  const nodeJson = parseJson(node.text) as
    | { responseNodes?: Array<{ responseId?: string }> }
    | undefined;
  if (!nodeJson || typeof nodeJson !== 'object') return parseFailure(item.id, node.status);
  const responseIds = (Array.isArray(nodeJson.responseNodes) ? nodeJson.responseNodes : [])
    .map(n => n?.responseId)
    .filter(Boolean);
  // A conversation with no response nodes has nothing to load: an empty read.
  if (responseIds.length === 0) return { kind: 'empty' };
  const responses = await s.queue.fetchOne({
    key: item.id,
    url: `${path}/load-responses`,
    method: 'POST',
    jsonBody: JSON.stringify({ responseIds }),
  });
  if (!responses) return { kind: 'deferred' };
  if (responses.text === undefined) return failedRead(s, item.id, responses);
  const loaded = parseJson(responses.text);
  if (loaded === undefined) return parseFailure(item.id, responses.status);
  const { turns, model } = parseGrokConversation(loaded, nodeJson);
  return threadOrEmpty(
    {
      id: item.id,
      // The read carries no title; the CLI keeps the listing's.
      title: '',
      url: `https://grok.com/chat/${item.id}`,
      model,
      source: capture(
        'grok',
        GROK_SOURCE_SCHEMA,
        `{"responseNode":${node.text},"loadResponses":${responses.text}}`,
      ),
    },
    turns,
  );
}

/** Turns of the opened conversation, read from the rendered page. */
async function pageTurns(s: SyncSession, id: string): Promise<NormalizedTurn[]> {
  await s.ctx.adapter.openConversation(s.ctx.frame, id);
  if (!(s.ctx.adapter instanceof GeminiAdapter)) {
    await s.ctx.page.waitForLoadState('networkidle', { timeout: 10000 }).catch(() => undefined);
    return markdownToTurns(await s.ctx.adapter.extractConversationMarkdown(s.ctx.frame));
  }
  return s.ctx.adapter.extractConversationTurns(s.ctx.frame);
}

async function readGemini(s: SyncSession, item: FetchItem): Promise<ReadOutcome> {
  if (!(await s.queue.space())) return { kind: 'deferred' };
  // The CLI sends the bare id; `hNvQHb` and the page accept either form.
  const bare = item.id.replace(/^c_/, '');
  const read = await fetchGeminiConversationPagesWithStatus(s.ctx.frame, item.id).catch(() => ({
    pages: [] as unknown[],
    answered: false,
    status: 0,
    unparseable: false,
  }));
  const exchangeTimes = exchangeTimesFromPages(read.pages);
  const known = exchangeTimes.filter((d): d is Date => d !== undefined);
  const createdAt =
    known.length > 0 ? new Date(Math.min(...known.map(d => d.getTime()))).toISOString() : undefined;
  const updatedAt =
    known.length > 0 ? new Date(Math.max(...known.map(d => d.getTime()))).toISOString() : undefined;
  const base = {
    id: item.id,
    title: '',
    url: `https://gemini.google.com/app/${bare}`,
    createdAt,
    updatedAt,
  };
  const parsed = parseGeminiConversationTurns(read.pages);
  if (parsed.turns.length > 0) {
    return threadOrEmpty(
      {
        ...base,
        model: parsed.model,
        source: capture(
          'gemini',
          GEMINI_SOURCE_SCHEMA,
          JSON.stringify({ rpc: 'hNvQHb', pages: read.pages }),
        ),
      },
      parsed.turns,
    );
  }
  // `hNvQHb` gave nothing usable: read the rendered page instead (§4.3).
  let turns: NormalizedTurn[] = [];
  let pageError: string | undefined;
  try {
    turns = await pageTurns(s, item.id);
  } catch (e) {
    pageError = errorMessage(e);
  }
  if (turns.length > 0) {
    assignExchangeTimesToTurns(
      turns.map(t => t.role),
      exchangeTimes,
    )?.forEach((ts, k) => {
      if (ts) turns[k].timestamp = ts;
    });
    const title = await s.ctx.frame.title().catch(() => '');
    const thread = finishThread(
      { ...base, title: title.replace(/\s*[|\-–]\s*Gemini.*$/i, '').trim() },
      turns,
    );
    if (thread) {
      return {
        kind: 'thread',
        thread,
        pageOnly: {
          id: item.id,
          status: read.status,
          kind: 'page-only',
          error: 'hNvQHb gave no turns; the conversation was read from the page',
        },
      };
    }
  }
  if (read.answered) return { kind: 'empty' };
  const status = read.status;
  return {
    kind: 'failure',
    failure: {
      id: item.id,
      status,
      kind: read.unparseable ? 'parse' : readFailureKind(status),
      error: read.unparseable
        ? 'the hNvQHb answer does not parse'
        : (pageError ?? (status ? `HTTP ${status}` : 'hNvQHb got no answer')),
    },
  };
}

/** The URL of a conversation of `provider`, for page reads. */
function conversationUrl(provider: string, id: string): string {
  switch (provider) {
    case 'chatgpt':
      return `https://chatgpt.com/c/${id}`;
    case 'claude':
      return `https://claude.ai/chat/${id}`;
    case 'grok':
      return `https://grok.com/chat/${id}`;
    default:
      return `https://gemini.google.com/app/${id.replace(/^c_/, '')}`;
  }
}

/** Page mode: read the rendered conversation (no source capture). */
async function readThroughPage(s: SyncSession, item: FetchItem): Promise<ReadOutcome> {
  if (!(await s.queue.space())) return { kind: 'deferred' };
  let turns: NormalizedTurn[];
  try {
    turns = await pageTurns(s, item.id);
  } catch (e) {
    return {
      kind: 'failure',
      failure: { id: item.id, status: 0, kind: 'network', error: errorMessage(e) },
    };
  }
  const title = await s.ctx.frame.title().catch(() => '');
  return threadOrEmpty(
    {
      id: item.id,
      title: title.replace(/\s*[|\-–]\s*(ChatGPT|Gemini|Claude|Grok).*$/i, '').trim(),
      url: conversationUrl(s.provider, item.id),
      accountContext: item.accountContext,
    },
    turns,
  );
}

/**
 * Answer one `fetchConversations` request. Every requested id is reported
 * exactly once, as a thread, an empty read, a failure or deferred; a Gemini
 * read only the page could answer is a thread (without a source capture)
 * and a `page-only` failure (§4.3, §5.5). Ids are reported as the request
 * spelled them.
 */
export async function fetchConversationReads(
  s: SyncSession,
  items: readonly FetchItem[],
): Promise<FetchResult> {
  const out: FetchResult = {
    threads: [],
    empty: [],
    failures: [],
    deferred: [],
    listingSource: s.listingSource,
  };
  for (const item of items) {
    let outcome: ReadOutcome;
    if (s.queue.stopped) {
      outcome = { kind: 'deferred' };
    } else if (s.listingSource === 'page') {
      outcome = await readThroughPage(s, item);
    } else {
      switch (s.provider) {
        case 'chatgpt':
          outcome = await readChatGpt(s, item);
          break;
        case 'claude':
          outcome = await readClaude(s, item);
          break;
        case 'grok':
          outcome = await readGrok(s, item);
          break;
        default:
          outcome = await readGemini(s, item);
          break;
      }
    }
    switch (outcome.kind) {
      case 'thread':
        out.threads.push(outcome.thread);
        if (outcome.pageOnly) out.failures.push(outcome.pageOnly);
        break;
      case 'empty':
        out.empty.push(
          outcome.accountContext
            ? { id: item.id, accountContext: outcome.accountContext }
            : { id: item.id },
        );
        break;
      case 'failure':
        out.failures.push(outcome.failure);
        break;
      case 'deferred':
        out.deferred.push(item.id);
        break;
    }
  }
  out.throttleStop = s.queue.throttleStop;
  return out;
}
