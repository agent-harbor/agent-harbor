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
 * `gemini.ts`) turn them into Markdown turns with citations. When an
 * endpoint yields nothing the conversation pages are scraped instead
 * (without a source capture).
 *
 * A listing that fails or comes back empty is never reported as an empty
 * account on its own: the login is checked again ({@link settleListing}),
 * because a signed-out page lists nothing too. Conversations whose reads
 * fail are returned as `failures`, so the CLI can report the sweep as
 * `partial` or `throttled` instead of `ok`.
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
} from '../adapters/gemini/history-rpc.js';
import { applySidebarRankTimes } from '../backfill-times.js';
import { CHATGPT_SOURCE_SCHEMA, chatGptTimeToIso, parseChatGptConversation } from './chatgpt.js';
import { CLAUDE_SOURCE_SCHEMA, parseClaudeConversation } from './claude.js';
import { GEMINI_SOURCE_SCHEMA, parseGeminiConversationTurns } from './gemini.js';
import { GROK_SOURCE_SCHEMA, parseGrokConversation } from './grok.js';
import { formatTurnsMarkdown, type ChatSourceCapture, type NormalizedTurn } from './markdown.js';
import { pageFetchTexts, type PageFetchRequest, type PageFetchResult } from './page-fetch.js';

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
}

export interface BackfillResult {
  accountEmail?: string;
  discovered: DiscoveredThread[];
  threads: BackfillThread[];
  /** Listed conversations (not skipped) whose reads failed. */
  failures: BackfillFailure[];
  /** How many of `failures` were refused by rate limiting (see {@link countThrottled}). */
  throttledCount: number;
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
 */
export function countThrottled(failures: readonly BackfillFailure[]): number {
  const saw429 = failures.some(f => f.status === 429);
  return failures.filter(f => f.status === 429 || (saw429 && f.status === 403)).length;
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

/** Assemble a {@link BackfillResult}, counting the throttled failures. */
function backfillResult(
  accountEmail: string | undefined,
  discovered: DiscoveredThread[],
  threads: BackfillThread[],
  failures: BackfillFailure[],
): BackfillResult {
  return { accountEmail, discovered, threads, failures, throttledCount: countThrottled(failures) };
}

export interface BackfillContext {
  frame: Frame;
  page: Page;
  adapter: ChatServiceAdapter;
  /** Most conversations to extract. */
  maxThreads: number;
  /** Conversation ids already stored (skipped unless re-extraction is forced). */
  skip: ReadonlySet<string>;
  /**
   * The provider's login check, re-run when a listing fails or comes back
   * empty ({@link settleListing}). The automation host polls the adapter's
   * `verifyLogin` until it settles.
   */
  checkLogin: () => Promise<LoginStatus>;
  /** Progress lines (stderr in the automation host). */
  log?: (line: string) => void;
}

/** Conversations fetched per in-page batch; bounds the size of one evaluate result. */
const DETAIL_BATCH = 12;
/** Concurrent requests within a batch. */
const DETAIL_CONCURRENCY = 3;
const FETCH_ATTEMPTS = 6;
const FETCH_TIMEOUT_MS = 30000;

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

/** Run same-origin requests in the page, in batches, logging progress. */
async function fetchInBatches(
  ctx: BackfillContext,
  label: string,
  requests: PageFetchRequest[],
  chatgptAuth = false,
): Promise<Map<string, PageFetchResult>> {
  const out = new Map<string, PageFetchResult>();
  for (let i = 0; i < requests.length; i += DETAIL_BATCH) {
    const batch = requests.slice(i, i + DETAIL_BATCH);
    const results: PageFetchResult[] = await ctx.frame
      .evaluate(pageFetchTexts, {
        requests: batch,
        concurrency: DETAIL_CONCURRENCY,
        maxAttempts: FETCH_ATTEMPTS,
        timeoutMs: FETCH_TIMEOUT_MS,
        chatgptAuth,
      })
      .catch((e: unknown) =>
        batch.map(
          (r): PageFetchResult => ({
            key: r.key,
            status: 0,
            error: e instanceof Error ? e.message : String(e),
          }),
        ),
      );
    for (const r of results) out.set(r.key, r);
    const failed = results.filter(r => r.text === undefined);
    ctx.log?.(
      `[backfill] ${label}: ${Math.min(i + DETAIL_BATCH, requests.length)}/${requests.length}` +
        (failed.length
          ? ` (${failed.length} failed: ${[...new Set(failed.map(f => f.error))].join(', ')})`
          : ''),
    );
  }
  return out;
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
 * Page-scraping fallback for providers whose listing endpoint returned
 * nothing: list from the sidebar and extract each opened conversation.
 * A conversation that fails to open or extract is added to `failures`.
 */
async function domFallback(
  ctx: BackfillContext,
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

// ---------------------------------------------------------------------------
// ChatGPT
// ---------------------------------------------------------------------------

/** In-page: the account email and every conversation of every workspace. */
async function listChatGptConversations(): Promise<{
  email?: string;
  /** A conversations request returned 2xx (possibly with no items). */
  answered: boolean;
  discovered: DiscoveredThread[];
}> {
  const discovered: DiscoveredThread[] = [];
  const seen = new Set<string>();
  let email: string | undefined;
  let token: string | undefined;
  let answered = false;
  for (let attempt = 0; attempt < 15 && !token; attempt++) {
    try {
      const resp = await fetch('/api/auth/session', { credentials: 'include' });
      if ((resp.headers.get('content-type') ?? '').includes('json')) {
        const session = (await resp.json()) as { accessToken?: string; user?: { email?: string } };
        token = session.accessToken;
        email = session.user?.email;
        break;
      }
    } catch {
      /* retry */
    }
    await new Promise(r => setTimeout(r, 2000));
  }
  if (!token) return { email, answered, discovered };
  const toIso = (val: unknown): string | undefined => {
    if (typeof val === 'number' && Number.isFinite(val) && val > 0) {
      return new Date(val > 1e11 ? val : val * 1000).toISOString();
    }
    if (typeof val === 'string' && val.trim()) {
      const d = new Date(val);
      if (!Number.isNaN(d.getTime())) return d.toISOString();
    }
    return undefined;
  };

  // Personal account first, then any team workspaces the account belongs to.
  const workspaceIds: (string | undefined)[] = [undefined];
  try {
    const cookie = document.cookie.match(/(?:^|;\s*)_account=([^;]+)/)?.[1];
    const fromCookie = cookie ? decodeURIComponent(cookie).trim() : '';
    if (fromCookie && !workspaceIds.includes(fromCookie)) workspaceIds.push(fromCookie);
    const resp = await fetch('/backend-api/accounts/check/v4-2023-04-27', {
      headers: { Authorization: `Bearer ${token}`, Accept: 'application/json' },
      credentials: 'include',
    });
    if (resp.ok) {
      const data = (await resp.json()) as {
        accounts?: Record<string, { account?: { account_id?: string } }>;
      };
      for (const key of Object.keys(data.accounts ?? {})) {
        const id = data.accounts?.[key]?.account?.account_id || key;
        if (id && id !== 'default' && !workspaceIds.includes(id)) workspaceIds.push(id);
      }
    }
  } catch {
    /* personal account only */
  }

  for (const wsId of workspaceIds) {
    const headers: Record<string, string> = {
      Authorization: `Bearer ${token}`,
      Accept: 'application/json',
    };
    if (wsId) headers['ChatGPT-Account-Id'] = wsId;
    for (const archived of [false, true]) {
      for (let offset = 0; offset < 5000; ) {
        const resp = await fetch(
          `/backend-api/conversations?offset=${offset}&limit=100&order=updated${archived ? '&is_archived=true' : ''}`,
          { headers, credentials: 'include' },
        );
        if (!resp.ok) break;
        answered = true;
        const data = (await resp.json()) as {
          items?: Array<{
            id?: string;
            title?: string;
            create_time?: unknown;
            update_time?: unknown;
          }>;
          total?: number;
        };
        const items = Array.isArray(data.items) ? data.items : [];
        if (items.length === 0) break;
        for (const item of items) {
          if (!item?.id || seen.has(item.id)) continue;
          seen.add(item.id);
          discovered.push({
            id: item.id,
            title: item.title?.trim() || undefined,
            url: `https://chatgpt.com/c/${item.id}`,
            createdAt: toIso(item.create_time),
            updatedAt: toIso(item.update_time),
            workspaceId: wsId,
          });
        }
        offset += items.length;
        if ((typeof data.total === 'number' && offset >= data.total) || items.length < 100) break;
      }
    }
  }
  return { email, answered, discovered };
}

export async function backfillChatGpt(ctx: BackfillContext): Promise<BackfillResult> {
  let listingError = 'the conversations endpoint did not answer (no session token, or HTTP error)';
  const listing = await ctx.frame.evaluate(listChatGptConversations).catch((e: unknown) => {
    listingError = errorMessage(e);
    return { email: undefined, answered: false, discovered: [] as DiscoveredThread[] };
  });
  const discovered = new Map(listing.discovered.map(d => [d.id, d]));
  const extracted = new Map<string, BackfillThread>();
  const failures: BackfillFailure[] = [];
  const targets = listing.discovered.filter(d => !ctx.skip.has(d.id)).slice(0, ctx.maxThreads);
  const fetched = await fetchInBatches(
    ctx,
    'chatgpt conversations',
    targets.map(t => ({
      key: t.id,
      url: `/backend-api/conversation/${encodeURIComponent(t.id)}`,
      headers: t.workspaceId ? { 'ChatGPT-Account-Id': t.workspaceId } : undefined,
    })),
    true,
  );
  for (const target of targets) {
    const body = fetched.get(target.id)?.text;
    if (body === undefined) {
      failures.push(fetchFailure(target.id, fetched.get(target.id)));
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
        workspaceId: target.workspaceId,
        source: capture('chatgpt', CHATGPT_SOURCE_SCHEMA, body),
      },
      turns,
    );
    if (thread) extracted.set(target.id, thread);
  }
  if (listing.discovered.length === 0) {
    await domFallback(ctx, discovered, extracted, failures, id => `https://chatgpt.com/c/${id}`);
  }
  await settleListing(
    ctx,
    'chatgpt',
    listingState(discovered.size, listing.answered, listingError),
  );
  return backfillResult(listing.email, [...discovered.values()], [...extracted.values()], failures);
}

// ---------------------------------------------------------------------------
// Claude
// ---------------------------------------------------------------------------

/** In-page: the account email and every conversation of every organization. */
async function listClaudeConversations(): Promise<{
  email?: string;
  /** The organizations endpoint returned a list (possibly empty). */
  answered: boolean;
  discovered: Array<DiscoveredThread & { model?: string }>;
}> {
  const discovered: Array<DiscoveredThread & { model?: string }> = [];
  const seen = new Set<string>();
  let email: string | undefined;
  let answered = false;
  const getJson = async (url: string): Promise<unknown> => {
    const resp = await fetch(url, {
      credentials: 'include',
      headers: { Accept: 'application/json' },
    });
    return resp.ok ? resp.json() : undefined;
  };
  try {
    const boot = (await getJson('/api/bootstrap')) as
      | { account?: { email_address?: string } }
      | undefined;
    email = boot?.account?.email_address;
  } catch {
    /* email stays unknown */
  }
  try {
    const orgs = await getJson('/api/organizations');
    answered = Array.isArray(orgs);
    for (const org of Array.isArray(orgs) ? (orgs as Array<{ uuid?: string }>) : []) {
      if (!org?.uuid) continue;
      const list = await getJson(`/api/organizations/${org.uuid}/chat_conversations`).catch(
        () => undefined,
      );
      if (!Array.isArray(list)) continue;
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
  } catch {
    /* listing failed; the caller falls back to the sidebar */
  }
  return { email, answered, discovered };
}

export async function backfillClaude(ctx: BackfillContext): Promise<BackfillResult> {
  let listingError = 'the organizations endpoint did not answer';
  const listing = await ctx.frame.evaluate(listClaudeConversations).catch((e: unknown) => {
    listingError = errorMessage(e);
    return {
      email: undefined,
      answered: false,
      discovered: [] as Array<DiscoveredThread & { model?: string }>,
    };
  });
  const discovered = new Map<string, DiscoveredThread>(listing.discovered.map(d => [d.id, d]));
  const extracted = new Map<string, BackfillThread>();
  const failures: BackfillFailure[] = [];
  const targets = listing.discovered.filter(d => !ctx.skip.has(d.id)).slice(0, ctx.maxThreads);
  const base = (t: DiscoveredThread) =>
    `/api/organizations/${encodeURIComponent(t.workspaceId ?? '')}/chat_conversations/${encodeURIComponent(t.id)}`;
  const fetched = await fetchInBatches(
    ctx,
    'claude conversations',
    targets.map(t => ({
      key: t.id,
      url: `${base(t)}?tree=True&rendering_mode=messages&render_all_tools=true`,
    })),
  );
  // Some conversation kinds reject the rendering options; retry those plainly.
  const retry = targets.filter(t => fetched.get(t.id)?.text === undefined);
  if (retry.length > 0) {
    const plain = await fetchInBatches(
      ctx,
      'claude conversations (plain)',
      retry.map(t => ({ key: t.id, url: base(t) })),
    );
    for (const [key, result] of plain) if (result.text !== undefined) fetched.set(key, result);
  }
  for (const target of targets) {
    const body = fetched.get(target.id)?.text;
    if (body === undefined) {
      failures.push(fetchFailure(target.id, fetched.get(target.id)));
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
  if (listing.discovered.length === 0) {
    await domFallback(ctx, discovered, extracted, failures, id => `https://claude.ai/chat/${id}`);
  }
  await settleListing(ctx, 'claude', listingState(discovered.size, listing.answered, listingError));
  return backfillResult(listing.email, [...discovered.values()], [...extracted.values()], failures);
}

// ---------------------------------------------------------------------------
// Grok
// ---------------------------------------------------------------------------

/** In-page: every conversation of the account, and whether the endpoint answered. */
async function listGrokConversations(
  maxItems: number,
): Promise<{ answered: boolean; discovered: DiscoveredThread[] }> {
  const discovered: DiscoveredThread[] = [];
  const seen = new Set<string>();
  let answered = false;
  try {
    let pageToken: string | undefined;
    for (let page = 0; page < 25 && discovered.length < maxItems; page++) {
      const url = pageToken
        ? `/rest/app-chat/conversations?pageSize=100&pageToken=${encodeURIComponent(pageToken)}`
        : '/rest/app-chat/conversations?pageSize=100';
      const resp = await fetch(url, {
        credentials: 'include',
        headers: { Accept: 'application/json' },
      });
      if (!resp.ok) break;
      answered = true;
      const data = (await resp.json()) as {
        conversations?: Array<Record<string, string | undefined>>;
        nextPageToken?: string;
      };
      const list = Array.isArray(data.conversations) ? data.conversations : [];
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
      if (!data.nextPageToken) break;
      pageToken = data.nextPageToken;
    }
  } catch {
    /* listing failed; the caller falls back to the sidebar */
  }
  return { answered, discovered };
}

export async function backfillGrok(ctx: BackfillContext): Promise<BackfillResult> {
  let listingError = 'the conversations endpoint did not answer';
  const { answered, discovered: listing } = await ctx.frame
    .evaluate(listGrokConversations, ctx.maxThreads)
    .catch((e: unknown) => {
      listingError = errorMessage(e);
      return { answered: false, discovered: [] as DiscoveredThread[] };
    });
  const discovered = new Map(listing.map(d => [d.id, d]));
  const extracted = new Map<string, BackfillThread>();
  const failures: BackfillFailure[] = [];
  const targets = listing.filter(d => !ctx.skip.has(d.id)).slice(0, ctx.maxThreads);
  const path = (id: string) => `/rest/app-chat/conversations/${encodeURIComponent(id)}`;
  const nodes = await fetchInBatches(
    ctx,
    'grok response trees',
    targets.map(t => ({ key: t.id, url: `${path(t.id)}/response-node?includeThreads=true` })),
  );
  const loadable = targets.filter(t => nodes.get(t.id)?.text !== undefined);
  for (const t of targets) {
    if (nodes.get(t.id)?.text === undefined) failures.push(fetchFailure(t.id, nodes.get(t.id)));
  }
  const responses = await fetchInBatches(
    ctx,
    'grok responses',
    loadable.flatMap(t => {
      const node = parseJson(nodes.get(t.id)?.text) as
        | { responseNodes?: Array<{ responseId?: string }> }
        | undefined;
      const responseIds = (node?.responseNodes ?? []).map(n => n.responseId).filter(Boolean);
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
    }),
  );
  for (const target of loadable) {
    const nodeBody = nodes.get(target.id)?.text;
    const responsesBody = responses.get(target.id)?.text;
    const node = parseJson(nodeBody);
    const loaded = parseJson(responsesBody);
    const responsesResult = responses.get(target.id);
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
  if (listing.length === 0) {
    await domFallback(ctx, discovered, extracted, failures, id => `https://grok.com/chat/${id}`);
  }
  await settleListing(ctx, 'grok', listingState(discovered.size, answered, listingError));
  return backfillResult(undefined, [...discovered.values()], [...extracted.values()], failures);
}

// ---------------------------------------------------------------------------
// Gemini (and any other provider, through the page)
// ---------------------------------------------------------------------------

/**
 * Gemini: list through the sidebar and `MaZiqc` (the adapter merges both),
 * read each conversation through `hNvQHb`, and fall back to the rendered page
 * when the RPC yields nothing. Other providers use the page path only.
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

  for (const [i, target] of targets.entries()) {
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
  return backfillResult(undefined, discovered, threads, failures);
}
