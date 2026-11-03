/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Chat-history sync, the host side: list a signed-in account's
 * conversations one page at a time and read them one at a time, as Markdown
 * turns plus the provider's raw payload (`listConversationEnvelopes` and
 * `fetchConversations`, `specs/Chat-History-Sync-State.md` §5, §5.7).
 *
 * Each provider is read through the JSON endpoints its own web app uses,
 * from inside the signed-in page (see `page-fetch.ts`). The raw response
 * bodies are kept verbatim as the thread's {@link ChatSourceCapture}, and the
 * per-provider normalizers (`chatgpt.ts`, `claude.ts`, `grok.ts`,
 * `gemini.ts`) turn them into Markdown turns with citations.
 *
 * Every request to the provider, listing pages included, goes through the
 * one {@link PacedQueue} of a host session: one request at a time, spaced,
 * retried with backoff, and stopped as soon as the provider throttles the
 * account. What the stop leaves unread is returned as `deferred`, for a
 * later run (`specs/Encrypted-Chat-History-Database.md` §6.6).
 *
 * Before a host session answers its first request, it establishes the
 * provider's account id ({@link SyncSession.ensureAccount}, §4.1.1, §4.1.2),
 * and every result carries it as `providerAccountId`. A session that cannot
 * establish a valid id answers every request with
 * {@link AccountIdUnavailableError} (JSON-RPC `-32007`).
 *
 * A listing that fails or comes back empty is never reported as an empty
 * account on its own: the login is checked again ({@link settleListing}),
 * because a signed-out page lists nothing too. Only a first listing that
 * failed for a reason other than throttling, on a page confirmed signed in,
 * falls back to the page's sidebar, and the session then reads the rendered
 * conversations (without a source capture); its results say
 * `listingSource: 'page'`.
 *
 * The stored turn schema is specified in
 * `specs/Encrypted-Chat-History-Database.md`.
 */

import type { Frame, Page } from 'playwright';
import type { ChatServiceAdapter } from '../adapters/base-adapter.js';
import type { ChatSummary, LoginStatus } from '../adapters/types.js';
import { GeminiAdapter } from '../adapters/gemini/index.js';
import {
  assignExchangeTimesToTurns,
  exchangeTimesFromPages,
  fetchGeminiConversationPagesWithStatus,
} from '../adapters/gemini/history-rpc.js';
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

/** A turn of a {@link BackfillThread}. */
export interface BackfillTurn extends NormalizedTurn {
  /** Position in the conversation, from 0. */
  index: number;
}

/** A conversation `fetchConversations` read. */
export interface BackfillThread {
  id: string;
  title: string;
  url: string;
  createdAt?: string;
  updatedAt?: string;
  model?: string;
  workspaceId?: string;
  /**
   * The account context the read was sent under (a ChatGPT account id or
   * `default`, a Claude organization uuid).
   */
  accountContext?: string;
  turns: BackfillTurn[];
  /** The whole conversation as `## User` / `## Assistant` Markdown. */
  markdown: string;
  /** The provider's raw payload; absent for page-scraped conversations. */
  source?: ChatSourceCapture;
}

/** A conversation found while listing. */
export interface DiscoveredThread {
  id: string;
  title?: string;
  url?: string;
  createdAt?: string;
  updatedAt?: string;
  workspaceId?: string;
}

/** Where the conversation list came from. */
export type ListingSource = 'api' | 'page';

/**
 * The profile turned out to be signed out after the host's login check: a
 * listing that failed or came back empty on a page the login check then
 * found signed out (see {@link settleListing}), or a session with no account
 * id on such a page, or a Claude bootstrap with no account
 * ({@link SyncSession.ensureAccount}). The automation host reports it as
 * JSON-RPC `AuthenticationFailed` (-32003), like a failed login check before
 * the listing.
 */
export class BackfillNotAuthenticatedError extends Error {
  readonly provider: string;
  /** `not-listed`: found while establishing the account id, before any listing. */
  readonly listing: 'empty' | 'failed' | 'not-listed';
  readonly loginStatus: LoginStatus['status'];

  constructor(
    provider: string,
    listing: 'empty' | 'failed' | 'not-listed',
    loginStatus: LoginStatus['status'],
    /** What showed the session signed out, when it was not the listing. */
    reason?: string,
  ) {
    super(
      `Not authenticated with ${provider}: ${
        reason ??
        `the conversation listing ${
          listing === 'empty' ? 'came back empty' : 'failed'
        } and the login check found a signed-out page`
      } (status=${loginStatus})`,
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

/**
 * The JSON-RPC code of {@link AccountIdUnavailableError}: `-32007`
 * (`AccountIdUnavailable`), the code after `-32006` in the automation
 * host's `JsonRpcErrorCode` (`specs/Encrypted-Chat-History-Database.md`
 * §6.5 "Reasons").
 */
export const ACCOUNT_ID_UNAVAILABLE_CODE = -32007;

/**
 * The name of the check of `specs/Chat-History-Sync-State.md` §4.1.2 that an
 * account id failed: `data.check` of the `-32007` answer, which the CLI
 * reports with the sweep's `account-id-unavailable` reason. The names are
 * stable; a new check gets a new name.
 *
 * - `chatgpt-user-id-missing`: `/api/auth/session` gave no JSON, or its
 *   `user` has no string `id`, on a page the login check does not find
 *   signed out.
 * - `chatgpt-user-id-shape`: `user.id` is not `user-` and 24 ASCII letters
 *   or digits.
 * - `claude-account-uuid-missing`: `/api/bootstrap` gave no JSON, or its
 *   `account` has no string `uuid` (an `account` of null is signed out,
 *   `-32003`).
 * - `claude-account-uuid-shape`: `account.uuid` is not a UUID.
 * - `gemini-snlm0e-missing`: `WIZ_global_data.SNlM0e` is absent (not a
 *   signed-in page) on a page the login check does not find signed out.
 * - `gemini-s06grb-missing`: `S06Grb` is absent or not a string.
 * - `gemini-s06grb-shape`: `S06Grb` is not 16 to 25 decimal digits.
 * - `gemini-id-confirmation-missing`: neither `W3Yyqf` nor `qDCSke` is
 *   present.
 * - `gemini-id-confirmation-mismatch`: a present `W3Yyqf` or `qDCSke`
 *   differs from `S06Grb`.
 * - `gemini-email-mismatch`: `oPEP7c` and the account control's label both
 *   carry an email, and the two differ.
 * - `grok-user-id-missing`: the paced `/api/auth/session` gave no JSON
 *   `session.userId`, on a page the login check does not find signed out.
 * - `grok-user-id-shape`: `session.userId` is not a UUID.
 * - `grok-user-id-cookie-mismatch`: the page can read the `x-userid`
 *   cookie, and it differs from `session.userId`.
 * - `account-id-request-throttled`: the request that reads the id (Claude's
 *   `/api/bootstrap`, Grok's `/api/auth/session`) was refused by the
 *   provider's rate limit (a throttle stop of the paced queue). `data`
 *   carries the `throttleStop`, and the CLI ends the sweep `throttled` with
 *   that window, as for a throttle stop of any other request (§4.1.1).
 * - `provider-has-no-account-id`: the provider has no account id rule, so
 *   it cannot be synced (§4.1 "Adding a provider").
 */
export type AccountIdCheck =
  | 'chatgpt-user-id-missing'
  | 'chatgpt-user-id-shape'
  | 'claude-account-uuid-missing'
  | 'claude-account-uuid-shape'
  | 'gemini-snlm0e-missing'
  | 'gemini-s06grb-missing'
  | 'gemini-s06grb-shape'
  | 'gemini-id-confirmation-missing'
  | 'gemini-id-confirmation-mismatch'
  | 'gemini-email-mismatch'
  | 'grok-user-id-missing'
  | 'grok-user-id-shape'
  | 'grok-user-id-cookie-mismatch'
  | 'account-id-request-throttled'
  | 'provider-has-no-account-id';

/**
 * The host session could not establish a valid provider account id
 * (`specs/Chat-History-Sync-State.md` §4.1.1): the automation host answers
 * the request with JSON-RPC {@link ACCOUNT_ID_UNAVAILABLE_CODE} and
 * {@link data}, and the CLI ends the sweep `account-id-unavailable`
 * without recording anything of it. The message never contains the
 * rejected value, which may be another identity of the person.
 */
export class AccountIdUnavailableError extends Error {
  readonly code = ACCOUNT_ID_UNAVAILABLE_CODE;
  readonly provider: string;
  readonly check: AccountIdCheck;
  /** The throttle stop of an `account-id-request-throttled` check. */
  readonly throttleStop?: ThrottleStop;

  constructor(
    provider: string,
    check: AccountIdCheck,
    detail: string,
    throttleStop?: ThrottleStop,
  ) {
    super(`No valid ${provider} account id for this session (${check}): ${detail}`);
    this.name = 'AccountIdUnavailableError';
    this.provider = provider;
    this.check = check;
    this.throttleStop = throttleStop;
  }

  /** The JSON-RPC error `data`: `{check, provider}`, and `throttleStop` when throttled. */
  get data(): { check: AccountIdCheck; provider: string; throttleStop?: ThrottleStop } {
    return this.throttleStop === undefined
      ? { check: this.check, provider: this.provider }
      : { check: this.check, provider: this.provider, throttleStop: this.throttleStop };
  }
}

/** How a provider's conversation listing ended. */
export type ListingState =
  | { kind: 'listed' }
  /** The listing answered, with no conversations. */
  | { kind: 'empty' }
  /** The listing got no answer, or threw. */
  | { kind: 'failed'; error: string };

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

function errorMessage(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

export interface BackfillContext {
  frame: Frame;
  page: Page;
  adapter: ChatServiceAdapter;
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
  /** An earlier host session of this sweep saw an HTTP 429, so a 403 stops the session. */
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
 * The request queue of one host session: every request to the provider
 * goes through it, one at a time, in in-page batches of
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
  /** ChatGPT only: the signed-in user's id (`user.id` of the session endpoint), unvalidated. */
  sessionUserId?: string;
  /** ChatGPT only: the session endpoint answered with JSON at least once. */
  sessionAnswered = false;
  /** ChatGPT only: the last JSON answer of the session endpoint had a `user`. */
  sessionHasUser = false;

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

  /** Whether this session saw an HTTP 429, or was told an earlier host session did. */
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

  /** One in-page {@link pageFetchTexts} call; carries its state and session fields over. */
  private async runBatch(batch: PageFetchRequest[], chatgptAuth: boolean): Promise<PageFetchBatch> {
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
    if (answer.sessionAnswered) {
      this.sessionAnswered = true;
      this.sessionHasUser = answer.sessionHasUser === true;
    }
    if (answer.throttleStop) this.throttleStop = answer.throttleStop;
    if (answer.outOfTime) this.outOfTime = true;
    return answer;
  }

  /**
   * ChatGPT: read `/api/auth/session` (paced, inside the page) and send
   * nothing else, so the session's account id is known before any other
   * request (`specs/Chat-History-Sync-State.md` §4.1.2). The page keeps a
   * session with a token for the requests that follow, so this adds no
   * request to a sweep whose session has a token.
   */
  async readChatGptSession(): Promise<void> {
    if (this.stopped) return;
    await this.runBatch([], true);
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
      const answer = await this.runBatch(batch, chatgptAuth);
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

// ---------------------------------------------------------------------------
// ChatGPT
// ---------------------------------------------------------------------------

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
): Promise<{ noToken: boolean; listings: (string | undefined)[] }> {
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
    return { noToken: true, listings: [] };
  }
  const accounts = parseJson(check?.text) as
    | { accounts?: Record<string, { account?: { account_id?: string } } | undefined> }
    | undefined;
  for (const [key, entry] of Object.entries(accounts?.accounts ?? {})) {
    const id = entry?.account?.account_id || key;
    if (id && id !== 'default' && !contexts.includes(id)) contexts.push(id);
  }
  return { noToken: false, listings: contexts.length > 0 ? contexts : [undefined] };
}

// ---------------------------------------------------------------------------
// Claude
// ---------------------------------------------------------------------------

/**
 * Every conversation of every organization. The account (`/api/bootstrap`,
 * the first request of a Claude listing) is read before, when the host
 * session establishes its account id ({@link SyncSession.ensureAccount}).
 */
async function listClaudeConversations(queue: PacedQueue): Promise<{
  /** The organizations endpoint returned a list (possibly empty). */
  answered: boolean;
  error: string;
  discovered: Array<DiscoveredThread & { model?: string }>;
  /** Organization uuids, in the order listed. */
  orgs: string[];
  /** Every organization's `chat_conversations` request answered with a list. */
  allOrgsAnswered: boolean;
}> {
  const discovered: Array<DiscoveredThread & { model?: string }> = [];
  const seen = new Set<string>();
  let error = 'the organizations endpoint did not answer';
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
    answered,
    error,
    discovered,
    orgs: orgIds,
    allOrgsAnswered: answered && allOrgsAnswered,
  };
}

// ---------------------------------------------------------------------------
// Per-conversation sync: `listConversationEnvelopes` and `fetchConversations`
// (`specs/Chat-History-Sync-State.md` §5, §5.7)
// ---------------------------------------------------------------------------

/**
 * The account fields of every successful `listConversationEnvelopes` and
 * `fetchConversations` result (§4.1.1, §5.7).
 */
export interface SessionAccountFields {
  /**
   * The provider's stable account id of §4.1.2 (ChatGPT `user.id`, Claude
   * `account.uuid` lowercased, Gemini `WIZ_global_data.S06Grb`, Grok
   * `session.userId` lowercased), established once per host session.
   */
  providerAccountId: string;
  /** The email label the session reported (§4.1.3), lowercased; absent when none. */
  accountEmail?: string;
}

/** The account a host session established ({@link SyncSession.ensureAccount}). */
interface SessionAccount {
  id: string;
  email?: string;
}

/** A listing page before the session's account fields are added. */
type ListedPage = Omit<EnvelopePage, keyof SessionAccountFields>;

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
export interface EnvelopePage extends SessionAccountFields {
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
export interface FetchResult extends SessionAccountFields {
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
  /** The email of the host's login check, set by the host; Grok's label when the session has none. */
  loginEmail?: string;
  /** Pages of the current Grok listing. */
  private grokPages = 0;
  /** The account, or why it could not be established; settled once per session. */
  private account?: Promise<SessionAccount>;

  constructor(
    readonly ctx: BackfillContext,
    readonly provider: string,
  ) {
    this.queue = new PacedQueue(ctx);
  }

  /**
   * The session's account id and email label (§4.1.1, §4.1.2), established
   * by the first request of the session, whichever it is (a replacement host
   * may be asked to read before it lists), before anything else is sent for
   * it. Later requests reuse the answer, a failure included: a session whose
   * id failed its check answers every request with the same
   * {@link AccountIdUnavailableError} and sends nothing more for the id.
   */
  ensureAccount(): Promise<SessionAccount> {
    this.account ??= establishAccount(this);
    return this.account;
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

// ---------------------------------------------------------------------------
// The account id of a host session (`specs/Chat-History-Sync-State.md`
// §4.1.1, §4.1.2)
// ---------------------------------------------------------------------------

/** ChatGPT's `user.id`: `user-` and 24 ASCII letters or digits. */
const CHATGPT_USER_ID = /^user-[A-Za-z0-9]{24}$/;
/** A UUID, as Claude's `account.uuid` and Grok's `session.userId` are (compared lowercased). */
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
/** Gemini's `S06Grb`: 16 to 25 decimal digits (21 observed, a Google account id). */
const GEMINI_ACCOUNT_ID = /^[0-9]{16,25}$/;
/** An email address, loosely: something@domain.tld with no spaces. */
const EMAIL = /^[^@\s]+@[^@\s]+\.[^@\s]+$/;

/** `value` as an email label (§4.1.3): trimmed and lowercased, or absent when it is not one. */
function emailLabel(value: unknown): string | undefined {
  if (typeof value !== 'string') return undefined;
  const email = value.trim().toLowerCase();
  return EMAIL.test(email) ? email : undefined;
}

/** The value of a JSON object's `key`, when `value` is an object. */
function field(value: unknown, key: string): unknown {
  return value !== null && typeof value === 'object'
    ? (value as Record<string, unknown>)[key]
    : undefined;
}

/**
 * The session gave no id at all. When the request for it was refused by the
 * provider's rate limit, that is a throttle stop like any other: `-32007`
 * with `account-id-request-throttled` and the stop, and nothing more is sent
 * (not even the login re-check). Otherwise a signed-out session gives none
 * either, so the login is checked again, as for an empty listing
 * ({@link settleListing}): a signed-out page answers `-32003`, anything else
 * `-32007` with `check`.
 */
async function missingAccountId(
  s: SyncSession,
  check: AccountIdCheck,
  detail: string,
): Promise<never> {
  const throttleStop = s.queue.throttleStop;
  if (throttleStop) {
    s.ctx.log?.(`[sync] ${s.provider} account id request throttled (HTTP ${throttleStop.status})`);
    throw new AccountIdUnavailableError(
      s.provider,
      'account-id-request-throttled',
      `${detail}; the provider refused the request by rate limiting (HTTP ${throttleStop.status})`,
      throttleStop,
    );
  }
  const login = await s.ctx.checkLogin().catch((): LoginStatus => ({ status: 'unknown' }));
  s.ctx.log?.(
    `[sync] ${s.provider} account id missing (${check}); login re-check: ${login.status}`,
  );
  if (login.status === 'not_authenticated') {
    throw new BackfillNotAuthenticatedError(
      s.provider,
      'not-listed',
      login.status,
      `${detail}, and the login check found a signed-out page`,
    );
  }
  throw new AccountIdUnavailableError(s.provider, check, detail);
}

/**
 * ChatGPT: `user.id` of `/api/auth/session`, the request the host sends for
 * the bearer token anyway (the page keeps the session, so the listing that
 * follows sends no second one). Read also when the JSON carries an `error`.
 * Never the workspace (`account.id`, the token's `chatgpt_account_id`), the
 * token's `sub` or `accounts/check`'s `account_user_id`: none is read here.
 */
async function chatGptAccount(s: SyncSession): Promise<SessionAccount> {
  const q = s.queue;
  await q.readChatGptSession();
  const id = q.sessionAnswered && q.sessionHasUser ? q.sessionUserId : undefined;
  if (id === undefined) {
    return missingAccountId(
      s,
      'chatgpt-user-id-missing',
      !q.sessionAnswered
        ? '/api/auth/session gave no JSON answer'
        : q.sessionHasUser
          ? 'the user of /api/auth/session has no id'
          : '/api/auth/session has no user',
    );
  }
  if (!CHATGPT_USER_ID.test(id)) {
    throw new AccountIdUnavailableError(
      'chatgpt',
      'chatgpt-user-id-shape',
      'user.id of /api/auth/session is not `user-` and 24 letters or digits',
    );
  }
  return { id, email: emailLabel(q.sessionEmail) };
}

/**
 * Claude: `account.uuid` of `/api/bootstrap`, the first request of a Claude
 * listing, sent once per session. A bootstrap whose `account` is null is a
 * signed-out session (-32003), not a missing id. Never an organization uuid.
 */
async function claudeAccount(s: SyncSession): Promise<SessionAccount> {
  const result = await s.queue.fetchOne({ key: 'bootstrap', url: '/api/bootstrap' });
  const account = field(parseJson(result?.text), 'account');
  if (account === null) {
    throw new BackfillNotAuthenticatedError(
      'claude',
      'not-listed',
      'not_authenticated',
      '/api/bootstrap reports no signed-in account',
    );
  }
  const uuid = field(account, 'uuid');
  if (typeof uuid !== 'string' || uuid === '') {
    return missingAccountId(
      s,
      'claude-account-uuid-missing',
      result?.text === undefined
        ? `/api/bootstrap did not answer (${result ? listingError(result, 'no body') : 'not sent'})`
        : 'the account of /api/bootstrap has no uuid',
    );
  }
  const id = uuid.toLowerCase();
  if (!UUID.test(id)) {
    throw new AccountIdUnavailableError(
      'claude',
      'claude-account-uuid-shape',
      'account.uuid of /api/bootstrap is not a UUID',
    );
  }
  return { id, email: emailLabel(field(account, 'email_address')) };
}

/** What the Gemini page's `WIZ_global_data` and account control hold. */
interface GeminiPageAccount {
  signedIn: boolean;
  id: unknown;
  /** The present values of `W3Yyqf` and `qDCSke`. */
  confirmations: unknown[];
  oPEP7c: unknown;
  /** The email in the account control's label. */
  controlEmail?: string;
}

/**
 * Gemini: `WIZ_global_data.S06Grb` of the page the listing RPCs are sent
 * from, read after the host's login check (its last navigation) and before
 * the first `MaZiqc`. No request is sent for it. Google obfuscates these key
 * names, so the value is trusted only when every check of §4.1.2 holds.
 */
async function geminiAccount(s: SyncSession): Promise<SessionAccount> {
  const page: GeminiPageAccount | undefined = await s.ctx.frame
    .evaluate((): GeminiPageAccount => {
      const wiz =
        (window as unknown as { WIZ_global_data?: Record<string, unknown> }).WIZ_global_data ?? {};
      const present = (v: unknown) => v !== undefined && v !== null && v !== '';
      // The account control's tag has changed across UI revisions
      // (<button>, then <a>), so match the label on any element.
      const emailRe = /[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}/;
      let controlEmail: string | undefined;
      for (const el of Array.from(
        document.querySelectorAll('[aria-label*="Google Account"], [data-email]'),
      )) {
        const m = (el.getAttribute('data-email') || el.getAttribute('aria-label') || '').match(
          emailRe,
        );
        if (m) {
          controlEmail = m[0];
          break;
        }
      }
      return {
        signedIn: present(wiz.SNlM0e),
        id: wiz.S06Grb,
        confirmations: [wiz.W3Yyqf, wiz.qDCSke].filter(present),
        oPEP7c: wiz.oPEP7c,
        controlEmail,
      };
    })
    .catch(() => undefined);
  if (!page?.signedIn) {
    return missingAccountId(
      s,
      'gemini-snlm0e-missing',
      page ? 'WIZ_global_data has no SNlM0e' : 'WIZ_global_data could not be read',
    );
  }
  const id = page.id;
  if (typeof id !== 'string' || id === '') {
    return missingAccountId(s, 'gemini-s06grb-missing', 'WIZ_global_data has no S06Grb');
  }
  if (!GEMINI_ACCOUNT_ID.test(id)) {
    throw new AccountIdUnavailableError(
      'gemini',
      'gemini-s06grb-shape',
      'S06Grb is not 16 to 25 digits',
    );
  }
  if (page.confirmations.length === 0) {
    throw new AccountIdUnavailableError(
      'gemini',
      'gemini-id-confirmation-missing',
      'neither W3Yyqf nor qDCSke is present to confirm S06Grb',
    );
  }
  if (page.confirmations.some(v => v !== id)) {
    throw new AccountIdUnavailableError(
      'gemini',
      'gemini-id-confirmation-mismatch',
      'W3Yyqf or qDCSke differs from S06Grb',
    );
  }
  const wizEmail = emailLabel(page.oPEP7c);
  const controlEmail = emailLabel(page.controlEmail);
  if (wizEmail && controlEmail && wizEmail !== controlEmail) {
    throw new AccountIdUnavailableError(
      'gemini',
      'gemini-email-mismatch',
      "oPEP7c and the account control's label name different emails",
    );
  }
  return { id, email: wizEmail ?? controlEmail };
}

/**
 * Grok: `session.userId` of one `GET /api/auth/session` through the paced
 * queue, the request the web app itself sends on load and the one request
 * the account id adds to a Grok session. Checked against the `x-userid`
 * cookie when the page can read it. Never `sessionId` or the linked X
 * account (`xUserId`, `xUsername`).
 */
async function grokAccount(s: SyncSession): Promise<SessionAccount> {
  const result = await s.queue.fetchOne({ key: 'auth-session', url: '/api/auth/session' });
  const session = field(parseJson(result?.text), 'session');
  const userId = field(session, 'userId');
  if (typeof userId !== 'string' || userId === '') {
    return missingAccountId(
      s,
      'grok-user-id-missing',
      !result
        ? 'the session request was not sent (the session stopped)'
        : result.text === undefined
          ? `/api/auth/session did not answer (${listingError(result, 'no body')})`
          : 'the session of /api/auth/session has no userId',
    );
  }
  const id = userId.toLowerCase();
  if (!UUID.test(id)) {
    throw new AccountIdUnavailableError(
      'grok',
      'grok-user-id-shape',
      'session.userId of /api/auth/session is not a UUID',
    );
  }
  const cookie = await s.ctx.frame
    .evaluate(() => {
      const raw = document.cookie
        .split(';')
        .map(c => c.trim())
        .find(c => c.startsWith('x-userid='));
      if (raw === undefined) return undefined;
      try {
        return decodeURIComponent(raw.slice('x-userid='.length));
      } catch {
        return raw.slice('x-userid='.length);
      }
    })
    .catch(() => undefined);
  if (cookie && cookie.trim().toLowerCase() !== id) {
    throw new AccountIdUnavailableError(
      'grok',
      'grok-user-id-cookie-mismatch',
      'session.userId differs from the x-userid cookie',
    );
  }
  return { id, email: emailLabel(field(session, 'email')) ?? s.loginEmail };
}

/** The provider's account id rule (§4.1.2); see {@link SyncSession.ensureAccount}. */
function establishAccount(s: SyncSession): Promise<SessionAccount> {
  switch (s.provider) {
    case 'chatgpt':
      return chatGptAccount(s);
    case 'claude':
      return claudeAccount(s);
    case 'gemini':
      return geminiAccount(s);
    case 'grok':
      return grokAccount(s);
    default:
      return Promise.reject(
        new AccountIdUnavailableError(
          s.provider,
          'provider-has-no-account-id',
          'the provider has no account id rule, so it cannot be synced',
        ),
      );
  }
}

/** The ChatGPT header context of a context name (`default` sends no header). */
function chatGptHeaderContext(name: string | undefined): string | undefined {
  return name === undefined || name === 'default' ? undefined : name;
}

/** A page that says only that the session is throttle-stopped. */
function throttledPage(s: SyncSession, contexts?: string[]): ListedPage {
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
async function settleFirstListingFailure(s: SyncSession, error: string): Promise<ListedPage> {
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

async function chatGptEnvelopePage(s: SyncSession, req: EnvelopePageRequest): Promise<ListedPage> {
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
    if (s.queue.throttleStop) return { ...throttledPage(s), contexts };
    const error = listingError(
      result,
      'the conversations endpoint answered with an unreadable body',
    );
    // Only a sweep's first request may fall back to the page; a later page
    // that fails ends the listing as an error (the CLI keeps what it stored).
    if (first) return settleFirstListingFailure(s, error);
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
    contexts,
    items,
    nextPageCursor: !end && nextOffset < CHATGPT_OFFSET_CAP ? String(nextOffset) : undefined,
    end,
    total,
    listingSource: 'api',
  };
}

async function claudeEnvelopePage(s: SyncSession): Promise<ListedPage> {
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
  const contexts = listing.orgs;
  if (s.queue.throttleStop) {
    return {
      contexts,
      items,
      end: false,
      listingSource: 'api',
      throttleStop: s.queue.throttleStop,
    };
  }
  if (!listing.answered) return settleFirstListingFailure(s, listing.error);
  if (items.length === 0 && listing.allOrgsAnswered) {
    await settleListing(s.ctx, 'claude', { kind: 'empty' });
  }
  return {
    contexts,
    items,
    end: listing.allOrgsAnswered,
    total: items.length,
    listingSource: 'api',
  };
}

async function grokEnvelopePage(s: SyncSession, req: EnvelopePageRequest): Promise<ListedPage> {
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
    if (s.queue.throttleStop) return throttledPage(s, contexts);
    const error = listingError(
      result,
      'the conversations endpoint answered with an unreadable body',
    );
    if (first && req.context === undefined) {
      return settleFirstListingFailure(s, error);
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
    contexts,
    items,
    nextPageCursor: !end && page < GROK_PAGE_CAP ? token : undefined,
    end,
    listingSource: 'api',
  };
}

async function geminiEnvelopePage(s: SyncSession): Promise<ListedPage> {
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
 * Answer one `listConversationEnvelopes` request: one page of one listing,
 * with the session's account fields (§5.7). The CLI decides the early stop;
 * nothing here knows the stored state.
 */
export async function listEnvelopePage(
  s: SyncSession,
  req: EnvelopePageRequest,
): Promise<EnvelopePage> {
  // The id first: a session whose id fails its check lists nothing (§4.1.1).
  const account = await s.ensureAccount();
  return {
    ...(await listedPage(s, req)),
    providerAccountId: account.id,
    accountEmail: account.email,
  };
}

async function listedPage(s: SyncSession, req: EnvelopePageRequest): Promise<ListedPage> {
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
  // The id first: a session whose id fails its check reads nothing (§4.1.1).
  const account = await s.ensureAccount();
  const out: FetchResult = {
    providerAccountId: account.id,
    accountEmail: account.email,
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
