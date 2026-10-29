/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * HBR6: the host side of the per-conversation sync
 * (`specs/Chat-History-Sync-State.md` §5.3 to §5.7, §9 tests 16 to 18), and
 * HBR8: the provider account id every host session establishes before its
 * first answer and reports in every result (§4.1.1, §4.1.2, §9 tests 24 and
 * 25).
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
 *   offset and every API request with its arrival time, so the assertions
 *   are on what the host asked for. ChatGPT and Grok share one origin and
 *   so one `/api/auth/session`: its default answer carries both shapes
 *   (ChatGPT's `user` and `accessToken`, Grok's `session`), and each host
 *   reads only its own. Every identity a session also carries (the ChatGPT
 *   workspace, the token's `sub`, `accounts/check`'s `account_user_id`, the
 *   Claude organization, Grok's `sessionId` and linked X account) is given
 *   the shape of a valid account id, so a host that took one of them for the
 *   id would pass its validation and be caught by the value.
 * - **Gemini** is served from gemini.google.com by request routing, because
 *   the adapter's page checks and `batchexecute` call need that origin. The
 *   page is the signed-in fixture of `gemini-login-fixtures.ts`, and the
 *   routing answers `MaZiqc` (paged by token) and `hNvQHb` in the real
 *   `batchexecute` framing (`chat-history-fixtures.ts`). The routing logs
 *   every request it sees, so a test can show that no request is sent for
 *   the Gemini account id.
 * - **`checkLogin`** answers `authenticated` instead of the host's 20-second
 *   `verifyLogin` poll: the login check of a fixture page proves nothing
 *   about a provider, and only an empty first listing or a missing account
 *   id asks. The account id tests also answer `not_authenticated`, to show
 *   that a missing id on a signed-out page is reported as signed out.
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
import {
  GEMINI_APP_URL,
  SIGNED_IN_ACCOUNT_ID,
  SIGNED_IN_EMAIL,
  SIGNED_IN_EMPTY_PAGE,
  SIGNED_IN_WIZ,
  signedInGeminiPage,
} from './gemini-login-fixtures.js';
import { ChatGptAdapter } from '../chatgpt/index.js';
import { ClaudeAdapter } from '../claude/index.js';
import { GrokAdapter } from '../grok/index.js';
import { GeminiAdapter } from '../gemini/index.js';
import type { ChatServiceAdapter } from '../base-adapter.js';
import {
  ACCOUNT_ID_UNAVAILABLE_CODE,
  AccountIdUnavailableError,
  BackfillNotAuthenticatedError,
  SyncSession,
  fetchConversationReads,
  listEnvelopePage,
  type AccountIdCheck,
  type BackfillContext,
  type EnvelopePage,
} from '../../chat-history/backfill.js';
import type { LoginStatus } from '../types.js';

const SESSION_EMAIL = 'quinn.example@example.test';
/** ChatGPT `user.id`: `user-` and 24 letters or digits (§4.1.2). Every id here is invented. */
const CHATGPT_USER_ID = 'user-Fx7Qm2Lp9Rt4Vb6Nc8Kd1Hs3';
/** Identities of the ChatGPT session that are not the account, shaped like its id. */
const CHATGPT_WORKSPACE_ID = 'user-Wk5Sp0Ac3Ex8Zz1Yy4Bb7Mm2';
const CHATGPT_TOKEN_SUB = 'user-Sb9Jw2Tq6Lx3Pn8Vd5Rk1Gc4';
const CHATGPT_ACCOUNT_USER_ID = 'user-Au6Hm1Qe7Zr4Wt9Cs2Fn5Lp8';
/** Claude `account.uuid`; the bootstrap serves it in upper case, the host reports it lowercased. */
const CLAUDE_ACCOUNT_UUID = '3f9c2a71-5b4e-4d8a-9c1f-7e2b6a0d4c58';
const CLAUDE_ORG = '8d1e4b27-6a3c-4f59-b0e2-1c7d9a5f3e86';
/** Grok `session.userId`, and the session's other UUID-shaped identities. */
const GROK_USER_ID = 'b7e3d9a2-4c61-4f08-8a5e-2d9c7b1f6e34';
const GROK_SESSION_ID = 'e1a4c7f0-2b5d-4e83-9f6a-0c3d8b2e5a71';
const GROK_X_USER_ID = 'c2f5a8d1-3e6b-4c94-a07b-1d4e9c3f6b82';
const GROK_EMAIL = 'robin.example@example.org';
/** A JWT-shaped access token whose `sub` and workspace claims look like account ids. */
const CHATGPT_ACCESS_TOKEN = [
  { alg: 'none', typ: 'JWT' },
  {
    sub: CHATGPT_TOKEN_SUB,
    'https://api.openai.com/auth': { chatgpt_account_id: CHATGPT_WORKSPACE_ID },
  },
]
  .map(part => Buffer.from(JSON.stringify(part)).toString('base64url'))
  .concat('signature')
  .join('.');

/** The default `/api/auth/session` answer: ChatGPT's shape and Grok's in one body. */
function defaultAuthSession(): Record<string, unknown> {
  return {
    user: { id: CHATGPT_USER_ID, email: SESSION_EMAIL },
    account: { id: CHATGPT_WORKSPACE_ID },
    accessToken: CHATGPT_ACCESS_TOKEN,
    session: {
      userId: GROK_USER_ID,
      email: GROK_EMAIL,
      sessionId: GROK_SESSION_ID,
      xUserId: GROK_X_USER_ID,
      xUsername: 'robin_example',
      organizationId: '',
    },
  };
}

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
  /** The `/api/auth/session` answer (ChatGPT and Grok). */
  authSession: unknown;
  /** The `/api/bootstrap` answer (Claude). */
  bootstrap: unknown;
  /** `accounts/check` entries (ChatGPT); none by default, so the context is `default`. */
  chatgptAccounts: Record<string, unknown>;
  /** The `x-userid` cookie the page is served with (Grok); none by default. */
  grokCookie?: string;
  /**
   * Paths answered HTTP 429 with a `Retry-After` of an hour, past the paced
   * queue's ceiling, so the first refusal is a throttle stop; none by default.
   */
  rateLimited?: string[];
}

function emptyState(): ServerState {
  return {
    chatgpt: { default: [], archived: [], pageSize: 100, includeTotal: true },
    chatgptReads: {},
    claude: {},
    grok: { listing: [], nodes: {}, responses: {} },
    authSession: defaultAuthSession(),
    bootstrap: {
      account: {
        uuid: CLAUDE_ACCOUNT_UUID.toUpperCase(),
        email_address: SESSION_EMAIL,
        memberships: [{ organization: { uuid: CLAUDE_ORG } }],
      },
    },
    chatgptAccounts: {},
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
  /** Every request but the page itself, with its arrival time. */
  requests: Array<{ path: string; at: number }> = [];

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
    if (p === '/') {
      const headers: Record<string, string> = { 'Content-Type': 'text/html' };
      if (s.grokCookie !== undefined) {
        headers['Set-Cookie'] = `x-userid=${encodeURIComponent(s.grokCookie)}; Path=/`;
      }
      res.writeHead(200, headers).end('<!doctype html><title>Fixture</title><main></main>');
      return;
    }
    if (p !== '/favicon.ico') this.requests.push({ path: p, at: Date.now() });
    if (s.rateLimited?.includes(p)) {
      res.writeHead(429, { 'Content-Type': 'application/json', 'Retry-After': '3600' }).end('{}');
      return;
    }
    // ChatGPT and Grok
    if (p === '/api/auth/session') return send(200, s.authSession);
    if (p === '/backend-api/accounts/check/v4-2023-04-27') {
      return send(200, { accounts: s.chatgptAccounts });
    }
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
    if (p === '/api/bootstrap') return send(200, s.bootstrap);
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

const authenticated = async (): Promise<LoginStatus> => ({ status: 'authenticated' });

/** A sync session over `page` for `provider`, as the host opens one. */
function session(
  page: Page,
  adapter: ChatServiceAdapter,
  provider: string,
  opts: { requestSpacingMs?: number; checkLogin?: () => Promise<LoginStatus> } = {},
): SyncSession {
  const ctx: BackfillContext = {
    frame: page.mainFrame(),
    page,
    adapter,
    checkLogin: opts.checkLogin ?? authenticated,
    requestSpacingMs: opts.requestSpacingMs ?? 0,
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
    server.requests = [];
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
    expect(listing[0].providerAccountId).toBe(CHATGPT_USER_ID);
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

    // Grok: 150 conversations, two pages of 100 and 50 (more than 50, the
    // read limit of the removed `backfillThreads` path).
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
    // A read of the sync path (§5.5, §5.7), beside the pacing of reads that
    // `chat-history-paced-reads.test.ts` covers: one conversation with turns, one with no messages (a fixture of the "empty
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
    expect(listing.providerAccountId).toBe(CLAUDE_ACCOUNT_UUID);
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

  // §9 test 24 (HBR8): every host session establishes the provider account
  // id of §4.1.2 before it answers its first request, from the source the
  // spec names, and reports it in every listing page and every read. The
  // session's other identities are shaped like valid ids (see the header),
  // so only the value tells the right source from a wrong one.
  test('reports the provider account id of each provider before the first listing page', async () => {
    test.setTimeout(240_000);
    const ids = { chatgpt: CHATGPT_USER_ID, claude: CLAUDE_ACCOUNT_UUID, grok: GROK_USER_ID };
    const notTheId = [
      CHATGPT_WORKSPACE_ID,
      CHATGPT_TOKEN_SUB,
      CHATGPT_ACCOUNT_USER_ID,
      CLAUDE_ORG,
      GROK_SESSION_ID,
      GROK_X_USER_ID,
    ];
    const paths = () => server.requests.map(r => r.path);
    const emptyChatGpt = { title: 'Nothing said', current_node: null, mapping: {} };

    // --- ChatGPT, with a normal session JSON and with one that carries the
    // error of a failed token refresh (it still names its user).
    for (const sessionError of [undefined, 'RefreshAccessTokenError']) {
      server.state = emptyState();
      server.state.authSession = {
        ...defaultAuthSession(),
        ...(sessionError ? { error: sessionError } : {}),
      };
      server.state.chatgptAccounts = {
        [CHATGPT_WORKSPACE_ID]: {
          account: {
            account_id: CHATGPT_WORKSPACE_ID,
            account_user_id: CHATGPT_ACCOUNT_USER_ID,
            structure: 'workspace',
          },
        },
      };
      server.state.chatgpt = {
        default: [
          { id: 'conv-a', update: 1_790_000_300 },
          { id: 'conv-b', update: 1_790_000_200 },
          { id: 'conv-c', update: 1_790_000_100 },
        ],
        archived: [],
        pageSize: 2,
        includeTotal: true,
      };
      server.state.chatgptReads = {
        'conv-a': { context: CHATGPT_WORKSPACE_ID, body: emptyChatGpt },
      };
      // A new document: the page keeps no session from an earlier case.
      await page.goto(`${server.origin}/`);
      server.requests = [];
      const s = session(page, new ChatGptAdapter(), 'chatgpt');
      const firstPage = await listEnvelopePage(s, {});
      // The session endpoint is the first request, and the only session GET.
      expect(paths()[0]).toBe('/api/auth/session');
      expect(firstPage.contexts).toEqual([CHATGPT_WORKSPACE_ID]);
      const secondPage = await listEnvelopePage(s, {
        context: CHATGPT_WORKSPACE_ID,
        pageCursor: firstPage.nextPageCursor,
      });
      expect(secondPage.end).toBe(true);
      const read = await fetchConversationReads(s, [
        { id: 'conv-a', accountContext: CHATGPT_WORKSPACE_ID },
      ]);
      expect(read.empty).toEqual([{ id: 'conv-a', accountContext: CHATGPT_WORKSPACE_ID }]);
      for (const result of [firstPage, secondPage, read]) {
        expect(result).toMatchObject({
          providerAccountId: ids.chatgpt,
          accountEmail: SESSION_EMAIL,
        });
        expect(notTheId).not.toContain(result.providerAccountId);
      }
      expect(paths().filter(p => p === '/api/auth/session')).toHaveLength(1);
    }
    // A replacement host whose first request is a read: the id first, then the read.
    await page.goto(`${server.origin}/`);
    server.requests = [];
    const chatgptReplacement = session(page, new ChatGptAdapter(), 'chatgpt');
    const replacementRead = await fetchConversationReads(chatgptReplacement, [
      { id: 'conv-a', accountContext: CHATGPT_WORKSPACE_ID },
    ]);
    expect(replacementRead.providerAccountId).toBe(ids.chatgpt);
    expect(paths()).toEqual(['/api/auth/session', '/backend-api/conversation/conv-a']);

    // --- Claude: `account.uuid` of the bootstrap (served upper case, reported
    // lowercased), sent once, as the listing's first request.
    server.state = emptyState();
    server.state.claude = {
      'claude-a': { uuid: 'claude-a', current_leaf_message_uuid: null, chat_messages: [] },
    };
    await page.goto(`${server.origin}/`);
    server.requests = [];
    const claude = session(page, new ClaudeAdapter(), 'claude');
    const claudeListing = await listEnvelopePage(claude, {});
    expect(paths()).toEqual([
      '/api/bootstrap',
      '/api/organizations',
      `/api/organizations/${CLAUDE_ORG}/chat_conversations`,
    ]);
    expect(claudeListing.contexts).toEqual([CLAUDE_ORG]);
    const claudeAgain = await listEnvelopePage(claude, {});
    const claudeRead = await fetchConversationReads(claude, [
      { id: 'claude-a', accountContext: CLAUDE_ORG },
    ]);
    expect(claudeRead.empty).toEqual([{ id: 'claude-a', accountContext: CLAUDE_ORG }]);
    for (const result of [claudeListing, claudeAgain, claudeRead]) {
      expect(result).toMatchObject({ providerAccountId: ids.claude, accountEmail: SESSION_EMAIL });
    }
    expect(paths().filter(p => p === '/api/bootstrap')).toHaveLength(1);
    server.requests = [];
    const claudeReplacement = session(page, new ClaudeAdapter(), 'claude');
    const claudeFirstRead = await fetchConversationReads(claudeReplacement, [
      { id: 'claude-a', accountContext: CLAUDE_ORG },
    ]);
    expect(claudeFirstRead.providerAccountId).toBe(ids.claude);
    expect(paths()[0]).toBe('/api/bootstrap');
    expect(paths().filter(p => p === '/api/bootstrap')).toHaveLength(1);

    // --- Grok: one paced `/api/auth/session` GET per host session, before
    // the first listing page, checked against the readable `x-userid` cookie.
    const spacingMs = 150;
    server.state = emptyState();
    server.state.grokCookie = GROK_USER_ID;
    server.state.grok.listing = Array.from(
      { length: 150 },
      (_, i) => `grok-${String(i).padStart(4, '0')}`,
    );
    server.state.grok.nodes = { 'grok-0000': { responseNodes: [] } };
    await page.goto(`${server.origin}/`);
    server.requests = [];
    const grok = session(page, new GrokAdapter(), 'grok', { requestSpacingMs: spacingMs });
    const grokPages = await listAll(grok, {});
    expect(grokPages.map(p => p.items.length)).toEqual([100, 50]);
    const grokRead = await fetchConversationReads(grok, [{ id: 'grok-0000' }]);
    expect(grokRead.empty).toEqual([{ id: 'grok-0000' }]);
    for (const result of [...grokPages, grokRead]) {
      expect(result).toMatchObject({ providerAccountId: ids.grok, accountEmail: GROK_EMAIL });
    }
    // Exactly one added request, first, and paced like the others.
    expect(paths()).toEqual([
      '/api/auth/session',
      '/rest/app-chat/conversations',
      '/rest/app-chat/conversations',
      '/rest/app-chat/conversations/grok-0000/response-node',
    ]);
    for (let i = 1; i < server.requests.length; i++) {
      expect(server.requests[i].at - server.requests[i - 1].at).toBeGreaterThanOrEqual(
        spacingMs - 5,
      );
    }
    server.requests = [];
    const grokReplacement = session(page, new GrokAdapter(), 'grok');
    const grokFirstRead = await fetchConversationReads(grokReplacement, [{ id: 'grok-0000' }]);
    expect(grokFirstRead.providerAccountId).toBe(ids.grok);
    expect(paths()).toEqual([
      '/api/auth/session',
      '/rest/app-chat/conversations/grok-0000/response-node',
    ]);

    // --- Gemini: `S06Grb` of the page, with no request sent for it. The
    // per-load `FdrFJe` is given an id's shape too. (Last: the routing
    // refuses every other origin.)
    const geminiRequests = await serveGeminiFixture(context, {
      listing: ['c_gem0001', 'c_gem0002'],
      reads: { gem0001: 'no-exchanges' },
      page: signedInGeminiPage({ wiz: { ...SIGNED_IN_WIZ, FdrFJe: '998877665544332211009' } }),
    });
    const geminiPage = await context.newPage();
    await geminiPage.goto(GEMINI_APP_URL);
    geminiRequests.length = 0;
    const gemini = session(geminiPage, new GeminiAdapter(), 'gemini');
    const geminiListing = await listEnvelopePage(gemini, {});
    expect(geminiListing.items).toHaveLength(2);
    // Only the listing RPC: nothing was sent for the id.
    expect(geminiRequests.length).toBeGreaterThan(0);
    expect(geminiRequests.filter(r => !r.endsWith('/data/batchexecute?rpcids=MaZiqc'))).toEqual([]);
    const geminiRead = await fetchConversationReads(gemini, [{ id: 'gem0001' }]);
    expect(geminiRead.empty).toEqual([{ id: 'gem0001' }]);
    for (const result of [geminiListing, geminiRead]) {
      expect(result).toMatchObject({
        providerAccountId: SIGNED_IN_ACCOUNT_ID,
        accountEmail: SIGNED_IN_EMAIL,
      });
    }
    const geminiReplacementPage = await context.newPage();
    await geminiReplacementPage.goto(GEMINI_APP_URL);
    geminiRequests.length = 0;
    const geminiReplacement = session(geminiReplacementPage, new GeminiAdapter(), 'gemini');
    const geminiFirstRead = await fetchConversationReads(geminiReplacement, [{ id: 'gem0001' }]);
    expect(geminiFirstRead.providerAccountId).toBe(SIGNED_IN_ACCOUNT_ID);
    expect(geminiRequests[0]).toMatch(/\/data\/batchexecute\?rpcids=hNvQHb$/);
  });

  // §9 test 25 (HBR8): an id that fails a check of §4.1.2 answers every
  // request of the session with -32007 and the check's name, and nothing is
  // listed or read. A missing id on a signed-out page is signed out instead.
  test('answers -32007 AccountIdUnavailable when the account id fails its check', async () => {
    test.setTimeout(180_000);
    const paths = () => server.requests.map(r => r.path);
    const signedOut = async (): Promise<LoginStatus> => ({ status: 'not_authenticated' });

    // --- ChatGPT: the shape of `user.id`, or none.
    const chatgptCases: Array<[Record<string, unknown>, AccountIdCheck]> = [
      [{ user: { id: 'user-tooShort', email: SESSION_EMAIL } }, 'chatgpt-user-id-shape'],
      [{ user: { id: CLAUDE_ACCOUNT_UUID, email: SESSION_EMAIL } }, 'chatgpt-user-id-shape'],
      [{ user: { id: `${CHATGPT_USER_ID}x` } }, 'chatgpt-user-id-shape'],
      [{ user: { email: SESSION_EMAIL } }, 'chatgpt-user-id-missing'],
    ];
    for (const [patch, check] of chatgptCases) {
      server.state = emptyState();
      server.state.authSession = { ...defaultAuthSession(), ...patch };
      await page.goto(`${server.origin}/`);
      server.requests = [];
      const s = session(page, new ChatGptAdapter(), 'chatgpt');
      await expectAccountIdCheck(listEnvelopePage(s, {}), check);
      // A later request, a read too, answers the same without asking again.
      await expectAccountIdCheck(fetchConversationReads(s, [{ id: 'conv-a' }]), check);
      expect(paths()).toEqual(['/api/auth/session']);
    }
    // A session JSON without a user, on a page the login check finds signed out.
    server.state = emptyState();
    server.state.authSession = {};
    await page.goto(`${server.origin}/`);
    const chatgptSignedOut = session(page, new ChatGptAdapter(), 'chatgpt', {
      checkLogin: signedOut,
    });
    expect(await failureOf(listEnvelopePage(chatgptSignedOut, {}))).toBeInstanceOf(
      BackfillNotAuthenticatedError,
    );

    // --- Claude: `account.uuid` not a UUID, or none.
    const claudeCases: Array<[unknown, AccountIdCheck]> = [
      [
        { account: { uuid: 'not-a-uuid', email_address: SESSION_EMAIL } },
        'claude-account-uuid-shape',
      ],
      [{ account: { uuid: CHATGPT_USER_ID } }, 'claude-account-uuid-shape'],
      [{ account: { email_address: SESSION_EMAIL } }, 'claude-account-uuid-missing'],
    ];
    for (const [bootstrap, check] of claudeCases) {
      server.state = emptyState();
      server.state.bootstrap = bootstrap;
      await page.goto(`${server.origin}/`);
      server.requests = [];
      await expectAccountIdCheck(
        listEnvelopePage(session(page, new ClaudeAdapter(), 'claude'), {}),
        check,
      );
      // A replacement host whose first request is a read reads nothing either.
      await expectAccountIdCheck(
        fetchConversationReads(session(page, new ClaudeAdapter(), 'claude'), [
          { id: 'claude-a', accountContext: CLAUDE_ORG },
        ]),
        check,
      );
      expect(paths()).toEqual(['/api/bootstrap', '/api/bootstrap']);
    }
    // `account` null is a signed-out bootstrap, not a missing id.
    server.state = emptyState();
    server.state.bootstrap = { account: null };
    expect(
      await failureOf(listEnvelopePage(session(page, new ClaudeAdapter(), 'claude'), {})),
    ).toBeInstanceOf(BackfillNotAuthenticatedError);

    // --- Grok: `session.userId` not a UUID, none, or not the cookie's.
    const grokCases: Array<[Partial<ServerState>, AccountIdCheck]> = [
      [
        { authSession: { session: { userId: 'not-a-uuid', email: GROK_EMAIL } } },
        'grok-user-id-shape',
      ],
      [{ authSession: { session: { userId: CHATGPT_USER_ID } } }, 'grok-user-id-shape'],
      [
        { authSession: { session: { sessionId: GROK_SESSION_ID, xUserId: GROK_X_USER_ID } } },
        'grok-user-id-missing',
      ],
      [{ grokCookie: GROK_X_USER_ID }, 'grok-user-id-cookie-mismatch'],
    ];
    for (const [patch, check] of grokCases) {
      server.state = { ...emptyState(), ...patch };
      server.state.grok.listing = ['grok-0000'];
      await page.goto(`${server.origin}/`);
      server.requests = [];
      const s = session(page, new GrokAdapter(), 'grok');
      await expectAccountIdCheck(listEnvelopePage(s, {}), check);
      await expectAccountIdCheck(fetchConversationReads(s, [{ id: 'grok-0000' }]), check);
      await expectAccountIdCheck(
        fetchConversationReads(session(page, new GrokAdapter(), 'grok'), [{ id: 'grok-0000' }]),
        check,
      );
      // One session GET per host session, and no listing or read request.
      expect(paths()).toEqual(['/api/auth/session', '/api/auth/session']);
    }
    // A 429 to the request that reads the id (Claude's bootstrap, Grok's
    // session GET) is a throttle stop like any other (§4.1.1): -32007 with
    // `account-id-request-throttled` and the stop, which the CLI records as
    // the profile's throttle window; no login re-check and nothing more is
    // sent, a read of the same session included.
    for (const [adapter, provider, path] of [
      [new ClaudeAdapter(), 'claude', '/api/bootstrap'],
      [new GrokAdapter(), 'grok', '/api/auth/session'],
    ] as const) {
      server.state = { ...emptyState(), rateLimited: [path] };
      await page.goto(`${server.origin}/`);
      server.requests = [];
      let loginChecks = 0;
      const s = session(page, adapter, provider, {
        checkLogin: async (): Promise<LoginStatus> => {
          loginChecks++;
          return { status: 'authenticated' };
        },
      });
      for (const run of [
        listEnvelopePage(s, {}),
        fetchConversationReads(s, [{ id: 'conv-a', accountContext: CLAUDE_ORG }]),
      ]) {
        await expectAccountIdCheck(run, 'account-id-request-throttled');
        expect(await failureOf(run)).toMatchObject({
          data: {
            check: 'account-id-request-throttled',
            provider,
            throttleStop: { status: 429, retryAfterSecs: 3600 },
          },
        });
      }
      expect(loginChecks).toBe(0);
      expect(paths()).toEqual([path]);
    }

    // The cookie agreeing (in another case) passes, as does no readable cookie.
    server.state = { ...emptyState(), grokCookie: GROK_USER_ID.toUpperCase() };
    await page.goto(`${server.origin}/`);
    expect(
      (await fetchConversationReads(session(page, new GrokAdapter(), 'grok'), [{ id: 'x' }]))
        .providerAccountId,
    ).toBe(GROK_USER_ID);

    // --- Gemini: no request is ever sent when the page's id fails a check.
    const geminiOpts: { listing: string[]; page?: string } = { listing: ['c_gem0001'] };
    const geminiRequests = await serveGeminiFixture(context, geminiOpts);
    const geminiPage = await context.newPage();
    const wiz = (patch: Record<string, string | undefined>) => ({ ...SIGNED_IN_WIZ, ...patch });
    const otherId = '104857600000000000099';
    const geminiCases: Array<[string, AccountIdCheck]> = [
      [signedInGeminiPage({ wiz: wiz({ SNlM0e: undefined }) }), 'gemini-snlm0e-missing'],
      [signedInGeminiPage({ wiz: wiz({ S06Grb: undefined }) }), 'gemini-s06grb-missing'],
      [
        signedInGeminiPage({ wiz: wiz({ S06Grb: '12345', W3Yyqf: '12345', qDCSke: '12345' }) }),
        'gemini-s06grb-shape',
      ],
      [
        signedInGeminiPage({
          wiz: wiz({ S06Grb: SIGNED_IN_EMAIL, W3Yyqf: SIGNED_IN_EMAIL, qDCSke: SIGNED_IN_EMAIL }),
        }),
        'gemini-s06grb-shape',
      ],
      [signedInGeminiPage({ wiz: wiz({ W3Yyqf: otherId }) }), 'gemini-id-confirmation-mismatch'],
      [signedInGeminiPage({ wiz: wiz({ qDCSke: otherId }) }), 'gemini-id-confirmation-mismatch'],
      [
        signedInGeminiPage({ wiz: wiz({ W3Yyqf: undefined, qDCSke: undefined }) }),
        'gemini-id-confirmation-missing',
      ],
      [
        signedInGeminiPage({ wiz: wiz({ oPEP7c: 'sam.example@example.test' }) }),
        'gemini-email-mismatch',
      ],
    ];
    for (const [html, check] of geminiCases) {
      geminiOpts.page = html;
      await geminiPage.goto(GEMINI_APP_URL);
      geminiRequests.length = 0;
      const s = session(geminiPage, new GeminiAdapter(), 'gemini');
      await expectAccountIdCheck(listEnvelopePage(s, {}), check);
      await expectAccountIdCheck(fetchConversationReads(s, [{ id: 'gem0001' }]), check);
      expect(geminiRequests).toEqual([]);
    }
    // Negative controls: one confirming key is enough, and without `oPEP7c`
    // the account control's email is the label.
    for (const [patch, email] of [
      [{ W3Yyqf: undefined }, SIGNED_IN_EMAIL],
      [{ oPEP7c: undefined }, SIGNED_IN_EMAIL],
    ] as const) {
      geminiOpts.page = signedInGeminiPage({ wiz: wiz(patch) });
      await geminiPage.goto(GEMINI_APP_URL);
      geminiRequests.length = 0;
      const s = session(geminiPage, new GeminiAdapter(), 'gemini');
      await expect(s.ensureAccount()).resolves.toEqual({ id: SIGNED_IN_ACCOUNT_ID, email });
      expect(geminiRequests).toEqual([]);
    }
  });
});

/** How the Gemini fixture answers `hNvQHb` for a conversation. */
type GeminiRead = 'no-exchanges' | 'garbage';

/**
 * Serve the signed-in Gemini fixture page (`page`, default
 * `SIGNED_IN_EMPTY_PAGE`; also under `/app/<id>`), answer `MaZiqc` with
 * `listing` in pages of 30 (the page token is the next start index) and
 * `hNvQHb` as `reads` says; refuse everything else. Returns the log of every
 * request the page made (the path, with `?rpcids=` for a `batchexecute`).
 */
async function serveGeminiFixture(
  context: BrowserContext,
  opts: { listing: string[]; reads?: Record<string, GeminiRead>; page?: string },
): Promise<string[]> {
  const requests: string[] = [];
  await context.route('**/*', async (route: Route) => {
    const url = new URL(route.request().url());
    const rpcId = url.searchParams.get('rpcids') ?? '';
    requests.push(`${url.host}${url.pathname}${rpcId ? `?rpcids=${rpcId}` : ''}`);
    if (url.host !== 'gemini.google.com') {
      await route.abort();
      return;
    }
    if (url.pathname.endsWith('/data/batchexecute')) {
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
        body: opts.page ?? SIGNED_IN_EMPTY_PAGE,
      });
      return;
    }
    await route.abort();
  });
  return requests;
}

/** The error `run` rejected with, or `undefined` when it resolved. */
async function failureOf(run: Promise<unknown>): Promise<unknown> {
  return run.then(
    () => undefined,
    (e: unknown) => e,
  );
}

/** `run` answers JSON-RPC -32007 naming `check` (`data.check`). */
async function expectAccountIdCheck(run: Promise<unknown>, check: AccountIdCheck): Promise<void> {
  const failure = await failureOf(run);
  expect(failure).toBeInstanceOf(AccountIdUnavailableError);
  expect(failure).toMatchObject({ code: ACCOUNT_ID_UNAVAILABLE_CODE, check, data: { check } });
  expect(ACCOUNT_ID_UNAVAILABLE_CODE).toBe(-32007);
}
