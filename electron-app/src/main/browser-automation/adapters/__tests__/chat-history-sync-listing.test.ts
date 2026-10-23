/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * HBR6: the host side of the per-conversation sync
 * (`specs/Chat-History-Sync-State.md` §5.3 to §5.7, §9 tests 16 to 18).
 *
 * These tests run the real sync code of the automation host
 * (`listEnvelopePage` and `fetchConversationReads` over one `SyncSession`
 * and its in-page paced queue) in real headless Chromium.
 *
 * Stand-ins, each because a test cannot own a real provider account:
 *
 * - **ChatGPT, Claude and Grok** are one `node:http` server on 127.0.0.1
 *   answering their JSON endpoints with the production shapes. Its ChatGPT
 *   listing pages by `offset`/`limit` with a page size of its own (shorter
 *   than the 100 asked for, as a server may answer), sorts by `update_time`,
 *   serves the archived listing (`is_archived=true`) and can omit `total` or
 *   report it as chatgpt.com does (a running count until the last page);
 *   the test changes its items between listings. It logs every listing
 *   offset, so the assertions are on what the host asked for.
 * - **Gemini** is served from gemini.google.com by request routing, because
 *   the adapter's page checks and `batchexecute` call need that origin. The
 *   page is the signed-in fixture of `gemini-login-fixtures.ts`, and the
 *   routing answers `MaZiqc` (paged by token) and `hNvQHb` in the real
 *   `batchexecute` framing (`chat-history-fixtures.ts`).
 * - **`checkLogin`** answers `authenticated` instead of the host's 20-second
 *   `verifyLogin` poll: the login check of a fixture page proves nothing
 *   about a provider, and only an empty first listing asks.
 *
 * The adapters are the real ones. Spacing is 0, as the CLI's tests set it.
 * Identities and ids are invented.
 */

import { test, expect } from '@playwright/test';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import type { Browser, BrowserContext, Page, Route } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import { batchExecuteBody } from './chat-history-fixtures.js';
import { GEMINI_APP_URL, SIGNED_IN_EMPTY_PAGE } from './gemini-login-fixtures.js';
import { ChatGptAdapter } from '../chatgpt/index.js';
import { ClaudeAdapter } from '../claude/index.js';
import { GrokAdapter } from '../grok/index.js';
import { GeminiAdapter } from '../gemini/index.js';
import type { ChatServiceAdapter } from '../base-adapter.js';
import {
  SyncSession,
  fetchConversationReads,
  listEnvelopePage,
  type BackfillContext,
  type EnvelopePage,
} from '../../chat-history/backfill.js';

const SESSION_EMAIL = 'quinn.example@example.test';
const SESSION_USER_ID = 'user-fixture-0001';
const CLAUDE_ORG = 'org-fixture-0001';

/** A ChatGPT listing item as the server stores it. */
interface ChatGptItem {
  id: string;
  /** Epoch seconds. */
  update: number;
}

/** What the fake provider server serves. */
interface ServerState {
  chatgpt: {
    default: ChatGptItem[];
    archived: ChatGptItem[];
    /** Items per listing page, whatever `limit` asks for. */
    pageSize: number;
    includeTotal: boolean;
    /**
     * Report `total` as chatgpt.com does (live check 2026-10-22): one more
     * than shown so far (`offset + n + 1`) on every page but the last, and
     * the real count only on the last. Without it, every page reports the
     * count.
     */
    runningTotal?: boolean;
  };
  /**
   * ChatGPT conversation bodies by id, each readable only under the account
   * context it names (`default`: no `ChatGPT-Account-Id` header). A string
   * is served verbatim; any other read answers 404, as a read under the
   * wrong account does.
   */
  chatgptReads: Record<string, { context: string; body: unknown }>;
  /** Claude conversation bodies by id (a string is served verbatim). */
  claude: Record<string, unknown>;
  grok: {
    /** Listing ids, newest first. */
    listing: string[];
    /** `response-node` and `load-responses` bodies by id (a string is served verbatim). */
    nodes: Record<string, unknown>;
    responses: Record<string, unknown>;
  };
}

function emptyState(): ServerState {
  return {
    chatgpt: { default: [], archived: [], pageSize: 100, includeTotal: true },
    chatgptReads: {},
    claude: {},
    grok: { listing: [], nodes: {}, responses: {} },
  };
}

class FakeProviders {
  private server!: Server;
  origin = '';
  state: ServerState = emptyState();
  /** `offset` of every ChatGPT listing request, with `is_archived`. */
  chatgptOffsets: Array<{ offset: number; archived: boolean }> = [];
  /** The account context (`ChatGPT-Account-Id`, else `default`) of every ChatGPT read. */
  chatgptReadContexts: string[] = [];

  async start(): Promise<void> {
    this.server = createServer((req, res) => this.handle(req, res));
    await new Promise<void>(resolve => this.server.listen(0, '127.0.0.1', resolve));
    this.origin = `http://127.0.0.1:${(this.server.address() as AddressInfo).port}`;
  }

  async stop(): Promise<void> {
    await new Promise<void>(resolve => this.server.close(() => resolve()));
  }

  private handle(req: IncomingMessage, res: ServerResponse): void {
    const url = new URL(req.url ?? '/', this.origin);
    const send = (status: number, body: unknown, type = 'application/json'): void => {
      res
        .writeHead(status, { 'Content-Type': type })
        .end(typeof body === 'string' ? body : JSON.stringify(body));
    };
    const p = url.pathname;
    const s = this.state;
    if (p === '/')
      return send(200, '<!doctype html><title>Fixture</title><main></main>', 'text/html');
    // ChatGPT
    if (p === '/api/auth/session') {
      return send(200, {
        user: { email: SESSION_EMAIL, id: SESSION_USER_ID },
        accessToken: 'test-access-token',
      });
    }
    if (p === '/backend-api/accounts/check/v4-2023-04-27') return send(200, { accounts: {} });
    if (p === '/backend-api/conversations') {
      const archived = url.searchParams.get('is_archived') === 'true';
      const offset = Number(url.searchParams.get('offset') ?? '0');
      this.chatgptOffsets.push({ offset, archived });
      const all = [...(archived ? s.chatgpt.archived : s.chatgpt.default)].sort(
        (a, b) => b.update - a.update,
      );
      const page = all.slice(offset, offset + s.chatgpt.pageSize);
      return send(200, {
        items: page.map(item => ({
          id: item.id,
          title: `Invented ${item.id}`,
          create_time: 1790000000,
          update_time: item.update,
        })),
        ...(s.chatgpt.includeTotal
          ? {
              total:
                s.chatgpt.runningTotal && offset + page.length < all.length
                  ? offset + page.length + 1
                  : all.length,
            }
          : {}),
        limit: 100,
        offset,
      });
    }
    const chatgptRead = p.match(/^\/backend-api\/conversation\/([^/]+)$/);
    if (chatgptRead) {
      const header = req.headers['chatgpt-account-id'];
      const context = typeof header === 'string' ? header : 'default';
      this.chatgptReadContexts.push(context);
      const entry = s.chatgptReads[decodeURIComponent(chatgptRead[1])];
      return entry === undefined || entry.context !== context
        ? send(404, { detail: 'Conversation not found' })
        : send(200, entry.body);
    }
    // Claude
    if (p === '/api/bootstrap') {
      return send(200, { account: { email_address: SESSION_EMAIL, uuid: SESSION_USER_ID } });
    }
    if (p === '/api/organizations') return send(200, [{ uuid: CLAUDE_ORG }]);
    const claude = p.match(/^\/api\/organizations\/([^/]+)\/chat_conversations(?:\/([^/]+))?$/);
    if (claude) {
      if (!claude[2]) {
        return send(
          200,
          Object.keys(s.claude).map(id => ({ uuid: id, name: `Invented ${id}` })),
        );
      }
      const body = s.claude[decodeURIComponent(claude[2])];
      return body === undefined ? send(404, { error: 'not found' }) : send(200, body);
    }
    // Grok
    if (p === '/rest/app-chat/conversations') {
      const start = Number(url.searchParams.get('pageToken') ?? '0');
      const size = Math.min(Number(url.searchParams.get('pageSize') ?? '100'), 100);
      const ids = s.grok.listing.slice(start, start + size);
      const next = start + size < s.grok.listing.length ? String(start + size) : undefined;
      return send(200, {
        conversations: ids.map((id, i) => ({
          conversationId: id,
          title: `Invented ${id}`,
          modifyTime: new Date(Date.UTC(2026, 9, 1) - (start + i) * 60_000).toISOString(),
        })),
        ...(next ? { nextPageToken: next } : {}),
      });
    }
    const grok = p.match(
      /^\/rest\/app-chat\/conversations\/([^/]+)\/(response-node|load-responses)$/,
    );
    if (grok) {
      const id = decodeURIComponent(grok[1]);
      const body = grok[2] === 'response-node' ? s.grok.nodes[id] : s.grok.responses[id];
      return body === undefined ? send(404, { error: 'not found' }) : send(200, body);
    }
    return send(404, { detail: 'Not found' });
  }
}

const authenticated = async () => ({ status: 'authenticated' as const });

/** A sync session over `page` for `provider`, as the host opens one. */
function session(page: Page, adapter: ChatServiceAdapter, provider: string): SyncSession {
  const ctx: BackfillContext = {
    frame: page.mainFrame(),
    page,
    adapter,
    // The old backfill path's read limit; the sync listing must ignore it.
    maxThreads: 50,
    skip: new Set<string>(),
    checkLogin: authenticated,
    requestSpacingMs: 0,
  };
  return new SyncSession(ctx, provider);
}

/** Follow a listing from its first page to its end, the way the CLI pages it. */
async function listAll(
  s: SyncSession,
  first: { context?: string; archived?: boolean },
): Promise<EnvelopePage[]> {
  const pages: EnvelopePage[] = [];
  let cursor: string | undefined;
  for (let i = 0; i < 100; i++) {
    const page = await listEnvelopePage(s, {
      context: i === 0 ? first.context : (first.context ?? 'default'),
      archived: first.archived,
      pageCursor: cursor,
    });
    pages.push(page);
    if (page.end || page.nextPageCursor === undefined) break;
    cursor = page.nextPageCursor;
  }
  return pages;
}

const ids = (pages: EnvelopePage[]) => [...new Set(pages.flatMap(p => p.items.map(i => i.id)))];

test.describe('chat-history sync listing and reads (real Chromium)', () => {
  let server: FakeProviders;
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;

  test.beforeAll(async () => {
    server = new FakeProviders();
    await server.start();
    browser = await launchTestBrowser();
  });

  test.afterAll(async () => {
    await browser?.close();
    await server?.stop();
  });

  test.beforeEach(async () => {
    context = await browser.newContext({ viewport: { width: 1600, height: 1000 } });
    page = await context.newPage();
    server.state = emptyState();
    server.chatgptOffsets = [];
    server.chatgptReadContexts = [];
  });

  test.afterEach(async () => {
    await context?.close();
  });

  test('chatgpt listing pages by offset with a one-item overlap and ends only at total or an empty page', async () => {
    const items = (n: number, prefix: string, base: number): ChatGptItem[] =>
      Array.from({ length: n }, (_, i) => ({
        id: `${prefix}-${String(i).padStart(4, '0')}`,
        update: base - i * 600,
      }));
    // Pages of 30: every page is short of the 100 asked for, with more to come.
    server.state.chatgpt = {
      default: items(70, 'conv', 1_790_100_000),
      archived: items(5, 'arch', 1_790_000_000),
      pageSize: 30,
      includeTotal: true,
    };
    await page.goto(`${server.origin}/`);
    const s = session(page, new ChatGptAdapter(), 'chatgpt');

    // The first call names the contexts and lists the first from the start.
    const listing = await listAll(s, {});
    expect(listing[0].contexts).toEqual(['default']);
    expect(listing[0].accountEmail).toBe(SESSION_EMAIL);
    expect(listing[0].providerUserId).toBe(SESSION_USER_ID);
    // Each page after the first starts one item back: n − 1.
    expect(server.chatgptOffsets).toEqual([
      { offset: 0, archived: false },
      { offset: 29, archived: false },
      { offset: 58, archived: false },
    ]);
    // Short pages are not the end; `total` is.
    expect(listing.map(p => p.end)).toEqual([false, false, true]);
    expect(listing.map(p => p.total)).toEqual([70, 70, 70]);
    // The overlap item: each page's last item is the next page's first.
    for (let i = 1; i < listing.length; i++) {
      expect(listing[i].items[0].id).toBe(listing[i - 1].items.at(-1)?.id);
    }
    expect(ids(listing)).toEqual(server.state.chatgpt.default.map(i => i.id));
    const first = listing[0].items[0];
    expect(first).toMatchObject({
      id: 'conv-0000',
      archived: false,
      accountContext: 'default',
      updatedAt: new Date(1_790_100_000 * 1000).toISOString(),
    });

    // The archived listing of the same context.
    server.chatgptOffsets = [];
    const archived = await listAll(s, { context: 'default', archived: true });
    expect(archived.map(p => p.end)).toEqual([true]);
    expect(archived[0].items.every(i => i.archived)).toBe(true);
    expect(ids(archived)).toEqual(server.state.chatgpt.archived.map(i => i.id));
    expect(server.chatgptOffsets).toEqual([{ offset: 0, archived: true }]);

    // Without `total`: the end is the page that holds nothing past the
    // overlap item, never a short page.
    server.state.chatgpt.includeTotal = false;
    server.chatgptOffsets = [];
    const untotalled = await listAll(s, { context: 'default' });
    expect(server.chatgptOffsets.map(o => o.offset)).toEqual([0, 29, 58, 69]);
    expect(untotalled.map(p => p.end)).toEqual([false, false, false, true]);
    expect(untotalled.every(p => p.total === undefined)).toBe(true);
    expect(ids(untotalled)).toHaveLength(70);

    // `total` as chatgpt.com reports it: a running count until the last
    // page. The end is still only the last page, and no page is cut short.
    server.state.chatgpt.includeTotal = true;
    server.state.chatgpt.runningTotal = true;
    server.chatgptOffsets = [];
    const running = await listAll(s, { context: 'default' });
    expect(server.chatgptOffsets.map(o => o.offset)).toEqual([0, 29, 58]);
    expect(running.map(p => p.total)).toEqual([31, 60, 70]);
    expect(running.map(p => p.end)).toEqual([false, false, true]);
    expect(ids(running)).toEqual(server.state.chatgpt.default.map(i => i.id));
    server.state.chatgpt.runningTotal = false;
    server.state.chatgpt.includeTotal = false;

    // An account with fewer items than one page ends at an empty page when
    // the server reports no total: the second request sees only the overlap.
    server.state.chatgpt.default = items(1, 'solo', 1_790_200_000);
    server.chatgptOffsets = [];
    const solo = await listAll(s, { context: 'default' });
    expect(server.chatgptOffsets.map(o => o.offset)).toEqual([0, 1]);
    expect(solo.map(p => p.end)).toEqual([false, true]);
    expect(solo[1].items).toEqual([]);

    // A change between listings: the continued conversation moves to the
    // front of the next listing, with its new update time.
    server.state.chatgpt.default = items(70, 'conv', 1_790_100_000);
    server.state.chatgpt.includeTotal = true;
    const continued = server.state.chatgpt.default[50];
    continued.update = 1_790_200_000;
    const next = await listEnvelopePage(s, { context: 'default' });
    expect(next.items[0]).toMatchObject({
      id: continued.id,
      updatedAt: new Date(1_790_200_000 * 1000).toISOString(),
    });
  });

  test('grok and gemini listings are not cut at the read limit', async () => {
    test.setTimeout(180_000);

    // Grok: 150 conversations, two pages of 100 and 50 (the session's
    // `maxThreads` is 50, the old read limit).
    server.state.grok.listing = Array.from(
      { length: 150 },
      (_, i) => `grok-${String(i).padStart(4, '0')}`,
    );
    await page.goto(`${server.origin}/`);
    const grok = session(page, new GrokAdapter(), 'grok');
    const grokPages = await listAll(grok, {});
    expect(grokPages[0].contexts).toEqual(['default']);
    expect(grokPages.map(p => p.items.length)).toEqual([100, 50]);
    expect(grokPages.map(p => p.end)).toEqual([false, true]);
    expect(ids(grokPages)).toEqual(server.state.grok.listing);

    // Gemini: 80 conversations in `MaZiqc` pages of 30; one answer with all.
    const geminiIds = Array.from({ length: 80 }, (_, i) => `c_gem${String(i).padStart(4, '0')}`);
    await serveGeminiFixture(context, { listing: geminiIds });
    const geminiPage = await context.newPage();
    await geminiPage.goto(GEMINI_APP_URL);
    const gemini = session(geminiPage, new GeminiAdapter(), 'gemini');
    const listed = await listEnvelopePage(gemini, {});
    expect(listed.contexts).toEqual(['default']);
    expect(listed.items).toHaveLength(80);
    expect(listed.items.map(i => `c_${i.id.replace(/^c_/, '')}`)).toEqual(geminiIds);
    // MaZiqc was followed to a page without a next token.
    expect(listed.end).toBe(true);
    // Only MaZiqc times, never synthesized ones.
    expect(listed.items[0].updatedAt).toBe(new Date(Date.UTC(2026, 9, 1)).toISOString());
  });

  test('chatgpt reads report empty and unparseable bodies and retry a 404 under the other listed context', async () => {
    // A read of the sync path (§5.5, §5.7), not of the old `backfillThreads`
    // path that `chat-history-paced-reads.test.ts` covers: one conversation
    // with turns, one with no messages (a fixture of the "empty
    // conversations" the spec asks the local chatgpt.com server to serve),
    // one whose body does not parse, and one readable only under the second
    // context that listed it.
    const message = (mid: string, role: string, text: string) => ({
      id: mid,
      author: { role },
      content: { content_type: 'text', parts: [text] },
      create_time: 1_790_000_000,
      recipient: 'all',
      metadata: {},
    });
    const body = (id: string, withTurns: boolean) => ({
      title: `Invented ${id}`,
      create_time: 1_790_000_000,
      update_time: 1_790_000_100,
      current_node: withTurns ? 'm2' : null,
      mapping: withTurns
        ? {
            m1: {
              id: 'm1',
              parent: null,
              children: ['m2'],
              message: message('m1', 'user', `ask ${id}`),
            },
            m2: {
              id: 'm2',
              parent: 'm1',
              children: [],
              message: message('m2', 'assistant', `answer ${id}`),
            },
          }
        : {},
    });
    server.state.chatgptReads = {
      'conv-read': { context: 'default', body: body('conv-read', true) },
      'conv-empty': { context: 'default', body: body('conv-empty', false) },
      'conv-bad': { context: 'default', body: 'not json {' },
      'conv-team': { context: 'acct-team-0001', body: body('conv-team', true) },
    };
    await page.goto(`${server.origin}/`);
    const s = session(page, new ChatGptAdapter(), 'chatgpt');
    // The session token the reads are sent with comes from the first listing.
    await listEnvelopePage(s, {});
    server.chatgptReadContexts = [];

    const read = await fetchConversationReads(s, [
      { id: 'conv-read', accountContext: 'default' },
      { id: 'conv-empty', accountContext: 'default' },
      { id: 'conv-bad', accountContext: 'default' },
      { id: 'conv-team', accountContext: 'default', otherContexts: ['acct-team-0001'] },
      { id: 'conv-missing', accountContext: 'default' },
    ]);
    expect(read.threads.map(t => t.id)).toEqual(['conv-read', 'conv-team']);
    expect(read.threads[0].source).toBeDefined();
    expect(read.threads[0].accountContext).toBe('default');
    // The context that answered is the one reported, so the CLI records it.
    expect(read.threads[1].accountContext).toBe('acct-team-0001');
    expect(read.empty).toEqual([{ id: 'conv-empty', accountContext: 'default' }]);
    expect(read.failures).toEqual([
      expect.objectContaining({ id: 'conv-bad', status: 200, kind: 'parse' }),
      expect.objectContaining({ id: 'conv-missing', status: 404, kind: 'not-found' }),
    ]);
    expect(read.deferred).toEqual([]);
    // One request per read, plus exactly one retry: the 404 under the
    // listing's own context, answered under the other one.
    expect(server.chatgptReadContexts).toEqual([
      'default',
      'default',
      'default',
      'default',
      'acct-team-0001',
      'default',
    ]);
  });

  test('claude grok and gemini report empty and unparseable reads', async () => {
    test.setTimeout(240_000);
    const human = (text: string) => ({
      uuid: 'm1',
      parent_message_uuid: '00000000-0000-4000-8000-000000000000',
      index: 0,
      sender: 'human',
      text,
      content: [{ type: 'text', text }],
    });
    const assistant = (text: string) => ({
      uuid: 'm2',
      parent_message_uuid: 'm1',
      index: 1,
      sender: 'assistant',
      content: [{ type: 'text', text }],
    });
    server.state.claude = {
      'claude-read': {
        uuid: 'claude-read',
        name: 'Readable',
        current_leaf_message_uuid: 'm2',
        chat_messages: [human('question'), assistant('answer')],
      },
      'claude-empty': {
        uuid: 'claude-empty',
        name: 'Nothing said',
        current_leaf_message_uuid: null,
        chat_messages: [],
      },
      'claude-bad': 'not json {',
    };
    await page.goto(`${server.origin}/`);

    // Claude: the listing names the organization as the context.
    const claude = session(page, new ClaudeAdapter(), 'claude');
    const listing = await listEnvelopePage(claude, {});
    expect(listing.contexts).toEqual([CLAUDE_ORG]);
    expect(listing.end).toBe(true);
    expect(listing.providerUserId).toBe(SESSION_USER_ID);
    const claudeRead = await fetchConversationReads(
      claude,
      ['claude-read', 'claude-empty', 'claude-bad'].map(id => ({
        id,
        accountContext: CLAUDE_ORG,
      })),
    );
    expect(claudeRead.threads.map(t => t.id)).toEqual(['claude-read']);
    expect(claudeRead.threads[0].source).toBeDefined();
    expect(claudeRead.threads[0].accountContext).toBe(CLAUDE_ORG);
    expect(claudeRead.empty).toEqual([{ id: 'claude-empty', accountContext: CLAUDE_ORG }]);
    expect(claudeRead.failures).toEqual([
      expect.objectContaining({ id: 'claude-bad', status: 200, kind: 'parse' }),
    ]);
    expect(claudeRead.deferred).toEqual([]);

    // Grok: no response nodes is an empty read; an unparseable answer is `parse`.
    server.state.grok = {
      listing: ['grok-read', 'grok-empty', 'grok-bad-node', 'grok-bad-responses', 'grok-missing'],
      nodes: {
        'grok-read': {
          responseNodes: [
            { responseId: 'u1', sender: 'human' },
            { responseId: 'a1', parentResponseId: 'u1', sender: 'assistant' },
          ],
        },
        'grok-empty': { responseNodes: [] },
        'grok-bad-node': '<html>not json</html>',
        'grok-bad-responses': { responseNodes: [{ responseId: 'u1', sender: 'human' }] },
      },
      responses: {
        'grok-read': {
          responses: [
            { responseId: 'u1', sender: 'human', message: 'question' },
            { responseId: 'a1', parentResponseId: 'u1', sender: 'assistant', message: 'answer' },
          ],
        },
        'grok-bad-responses': 'garbage',
      },
    };
    const grok = session(page, new GrokAdapter(), 'grok');
    const grokRead = await fetchConversationReads(
      grok,
      server.state.grok.listing.map(id => ({ id })),
    );
    expect(grokRead.threads.map(t => t.id)).toEqual(['grok-read']);
    expect(grokRead.empty).toEqual([{ id: 'grok-empty' }]);
    expect(grokRead.failures).toEqual([
      expect.objectContaining({ id: 'grok-bad-node', status: 200, kind: 'parse' }),
      expect.objectContaining({ id: 'grok-bad-responses', status: 200, kind: 'parse' }),
      expect.objectContaining({ id: 'grok-missing', status: 404, kind: 'not-found' }),
    ]);

    // Gemini: `hNvQHb` answers with no exchanges (and the page shows none):
    // empty. An undecodable answer (and nothing on the page): `parse`. One
    // read per request, as the CLI sends them. The CLI sends bare ids.
    await serveGeminiFixture(context, {
      listing: [],
      reads: { gemempty: 'no-exchanges', gembad: 'garbage' },
    });
    const geminiPage = await context.newPage();
    await geminiPage.goto(GEMINI_APP_URL);
    const gemini = session(geminiPage, new GeminiAdapter(), 'gemini');
    const empty = await fetchConversationReads(gemini, [{ id: 'gemempty' }]);
    expect(empty.empty).toEqual([{ id: 'gemempty' }]);
    expect(empty.threads).toEqual([]);
    expect(empty.failures).toEqual([]);
    await geminiPage.goto(GEMINI_APP_URL);
    const bad = await fetchConversationReads(gemini, [{ id: 'gembad' }]);
    expect(bad.threads).toEqual([]);
    expect(bad.empty).toEqual([]);
    expect(bad.failures).toEqual([
      expect.objectContaining({ id: 'gembad', status: 200, kind: 'parse' }),
    ]);
  });
});

/** How the Gemini fixture answers `hNvQHb` for a conversation. */
type GeminiRead = 'no-exchanges' | 'garbage';

/**
 * Serve the signed-in Gemini fixture page (also under `/app/<id>`), answer
 * `MaZiqc` with `listing` in pages of 30 (the page token is the next start
 * index) and `hNvQHb` as `reads` says; refuse everything else.
 */
async function serveGeminiFixture(
  context: BrowserContext,
  opts: { listing: string[]; reads?: Record<string, GeminiRead> },
): Promise<void> {
  await context.route('**/*', async (route: Route) => {
    const url = new URL(route.request().url());
    if (url.host !== 'gemini.google.com') {
      await route.abort();
      return;
    }
    if (url.pathname.endsWith('/data/batchexecute')) {
      const rpcId = url.searchParams.get('rpcids') ?? '';
      const form = new URLSearchParams(route.request().postData() ?? '');
      const call = JSON.parse(form.get('f.req') ?? '[[[]]]') as [[[string, string]]];
      const args = JSON.parse(call[0][0][1] ?? '[]') as unknown[];
      if (rpcId === 'MaZiqc') {
        const start = typeof args[1] === 'string' ? Number(args[1]) : 0;
        const ids = opts.listing.slice(start, start + 30);
        const next = start + 30 < opts.listing.length ? String(start + 30) : null;
        const rows = ids.map((id, i) => [
          id,
          `Invented ${id}`,
          null,
          null,
          null,
          [Date.UTC(2026, 9, 1) / 1000 - (start + i) * 60, 0],
        ]);
        await route.fulfill({
          status: 200,
          contentType: 'application/json; charset=utf-8',
          body: batchExecuteBody('MaZiqc', [null, next, rows]),
        });
        return;
      }
      if (rpcId === 'hNvQHb') {
        const id = String(args[0] ?? '').replace(/^c_/, '');
        const how = opts.reads?.[id];
        await route.fulfill({
          status: 200,
          contentType: 'application/json; charset=utf-8',
          body:
            how === 'garbage'
              ? ")]}'\n\nnot a batchexecute body"
              : batchExecuteBody('hNvQHb', [[], null]),
        });
        return;
      }
      await route.fulfill({ status: 500, body: 'unexpected rpc' });
      return;
    }
    if (url.pathname === '/app' || url.pathname.startsWith('/app/')) {
      await route.fulfill({
        status: 200,
        contentType: 'text/html; charset=utf-8',
        body: SIGNED_IN_EMPTY_PAGE,
      });
      return;
    }
    await route.abort();
  });
}
