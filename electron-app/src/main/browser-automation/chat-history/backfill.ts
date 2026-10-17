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
 * The RPC contract (`backfillThreads`) and the stored turn schema are
 * specified in `specs/Encrypted-Chat-History-Database.md`.
 */

import type { Frame, Page } from 'playwright';
import type { ChatServiceAdapter } from '../adapters/base-adapter.js';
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

export interface BackfillResult {
  accountEmail?: string;
  discovered: DiscoveredThread[];
  threads: BackfillThread[];
}

export interface BackfillContext {
  frame: Frame;
  page: Page;
  adapter: ChatServiceAdapter;
  /** Most conversations to extract. */
  maxThreads: number;
  /** Conversation ids already stored (skipped unless re-extraction is forced). */
  skip: ReadonlySet<string>;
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
 */
async function domFallback(
  ctx: BackfillContext,
  discovered: Map<string, DiscoveredThread>,
  extracted: Map<string, BackfillThread>,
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
    } catch {
      /* skip a conversation that fails to open or extract */
    }
  }
}

// ---------------------------------------------------------------------------
// ChatGPT
// ---------------------------------------------------------------------------

/** In-page: the account email and every conversation of every workspace. */
async function listChatGptConversations(): Promise<{
  email?: string;
  discovered: DiscoveredThread[];
}> {
  const discovered: DiscoveredThread[] = [];
  const seen = new Set<string>();
  let email: string | undefined;
  let token: string | undefined;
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
  if (!token) return { email, discovered };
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
  return { email, discovered };
}

export async function backfillChatGpt(ctx: BackfillContext): Promise<BackfillResult> {
  const listing = await ctx.frame
    .evaluate(listChatGptConversations)
    .catch(() => ({ email: undefined, discovered: [] as DiscoveredThread[] }));
  const discovered = new Map(listing.discovered.map(d => [d.id, d]));
  const extracted = new Map<string, BackfillThread>();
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
    await domFallback(ctx, discovered, extracted, id => `https://chatgpt.com/c/${id}`);
  }
  return {
    accountEmail: listing.email,
    discovered: [...discovered.values()],
    threads: [...extracted.values()],
  };
}

// ---------------------------------------------------------------------------
// Claude
// ---------------------------------------------------------------------------

/** In-page: the account email and every conversation of every organization. */
async function listClaudeConversations(): Promise<{
  email?: string;
  discovered: Array<DiscoveredThread & { model?: string }>;
}> {
  const discovered: Array<DiscoveredThread & { model?: string }> = [];
  const seen = new Set<string>();
  let email: string | undefined;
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
  return { email, discovered };
}

export async function backfillClaude(ctx: BackfillContext): Promise<BackfillResult> {
  const listing = await ctx.frame.evaluate(listClaudeConversations).catch(() => ({
    email: undefined,
    discovered: [] as Array<DiscoveredThread & { model?: string }>,
  }));
  const discovered = new Map<string, DiscoveredThread>(listing.discovered.map(d => [d.id, d]));
  const extracted = new Map<string, BackfillThread>();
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
    await domFallback(ctx, discovered, extracted, id => `https://claude.ai/chat/${id}`);
  }
  return {
    accountEmail: listing.email,
    discovered: [...discovered.values()],
    threads: [...extracted.values()],
  };
}

// ---------------------------------------------------------------------------
// Grok
// ---------------------------------------------------------------------------

/** In-page: every conversation of the account. */
async function listGrokConversations(maxItems: number): Promise<DiscoveredThread[]> {
  const discovered: DiscoveredThread[] = [];
  const seen = new Set<string>();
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
  return discovered;
}

export async function backfillGrok(ctx: BackfillContext): Promise<BackfillResult> {
  const listing = await ctx.frame
    .evaluate(listGrokConversations, ctx.maxThreads)
    .catch(() => [] as DiscoveredThread[]);
  const discovered = new Map(listing.map(d => [d.id, d]));
  const extracted = new Map<string, BackfillThread>();
  const targets = listing.filter(d => !ctx.skip.has(d.id)).slice(0, ctx.maxThreads);
  const path = (id: string) => `/rest/app-chat/conversations/${encodeURIComponent(id)}`;
  const nodes = await fetchInBatches(
    ctx,
    'grok response trees',
    targets.map(t => ({ key: t.id, url: `${path(t.id)}/response-node?includeThreads=true` })),
  );
  const loadable = targets.filter(t => nodes.get(t.id)?.text !== undefined);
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
    await domFallback(ctx, discovered, extracted, id => `https://grok.com/chat/${id}`);
  }
  return { discovered: [...discovered.values()], threads: [...extracted.values()] };
}

// ---------------------------------------------------------------------------
// Gemini (and any other provider, through the page)
// ---------------------------------------------------------------------------

/**
 * Gemini: list through the sidebar and `MaZiqc` (the adapter merges both),
 * read each conversation through `hNvQHb`, and fall back to the rendered page
 * when the RPC yields nothing. Other providers use the page path only.
 */
export async function backfillThroughPage(
  ctx: BackfillContext,
  provider: string,
): Promise<BackfillResult> {
  const listed = await ctx.adapter
    .listThreads(ctx.frame, { limit: ctx.maxThreads })
    .catch(() => []);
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
    } catch {
      /* continue with the next conversation */
    }
    if ((i + 1) % 10 === 0 || i + 1 === targets.length) {
      ctx.log?.(`[backfill] ${provider} conversations: ${i + 1}/${targets.length}`);
    }
  }
  return { discovered, threads };
}
