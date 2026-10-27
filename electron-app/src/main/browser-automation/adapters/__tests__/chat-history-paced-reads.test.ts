/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * HBR3: the ChatGPT backfill reads paced, honours `Retry-After`, stops when
 * the account is throttled, and reads every conversation under the account
 * context that listed it (`specs/Encrypted-Chat-History-Database.md` §6.6).
 *
 * These tests run the real sync host code (`listEnvelopePage` and
 * `fetchConversationReads` over one `SyncSession`: its listing, the in-page
 * `pageFetchTexts` queue and the conversation reads) in real headless
 * Chromium against a real HTTP server on 127.0.0.1 that plays chatgpt.com.
 * {@link sweep} drives one host session the way the CLI sweeps it
 * (`specs/Chat-History-Sync-State.md` §5): every listing page of every
 * context first, then one read per request. The tests were written for the
 * `backfillThreads` path, which HBR8 removed; the pacing rules they check
 * are the queue's, which the sync path shares.
 *
 * Stand-ins, each because a test cannot own a real ChatGPT account:
 *
 * - **The provider** is a `node:http` server, not request routing. It answers
 *   `/api/auth/session`, `accounts/check`, the conversation listing and the
 *   conversation reads with the production endpoint shapes (the conversation
 *   body follows the fixture of `chat-history-chatgpt.test.ts`), and it logs
 *   every request with its arrival time, its `ChatGPT-Account-Id` header and
 *   its attempt number. The assertions are on that log. Its account model
 *   (a listing without the header answers for the `_account` cookie's
 *   account, a read without the header resolves to the personal account, a
 *   read under the wrong account answers 404) is the hypothesis of the HBR3
 *   code-reading diagnosis; HBR5's run on the affected profile confirms or
 *   refutes it from the per-context counts the host logs.
 * - **`checkLogin`** records its calls and answers a fixed status, instead of
 *   the host's 20-second `verifyLogin` poll: the login check of a fixture page
 *   proves nothing about ChatGPT, and the tests only need to know whether the
 *   backfill asked.
 * - **The adapter** is the real `ChatGptAdapter` with its two page-scraping
 *   entry points counted (they still run the real code), so a test can assert
 *   that a throttled listing never falls back to scraping the page.
 *
 * Durations are shortened through `BackfillContext.pacing` and
 * `requestSpacingMs` (200 ms here, 2 s in production); the timing assertions
 * use the configured values. Gaps are measured on the server, so they carry
 * the loopback delivery jitter of both requests: {@link CLOCK_SLACK_MS}.
 */

import { test, expect } from '@playwright/test';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import type { Browser, BrowserContext, Frame, Page } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import { ChatGptAdapter } from '../chatgpt/index.js';
import type { ListChatsOptions, LoginStatus } from '../types.js';
import {
  BackfillNotAuthenticatedError,
  SyncSession,
  fetchConversationReads,
  listEnvelopePage,
  type BackfillContext,
  type BackfillThread,
  type EnvelopePage,
  type ReadFailure,
  type ThrottleStop,
} from '../../chat-history/backfill.js';

const SPACING_MS = 200;
/** Server-side timestamps of two requests can each be off by about a millisecond. */
const CLOCK_SLACK_MS = 3;
const MAX_ATTEMPTS = 6;
const PERSONAL = 'acct-personal-0001';
const TEAM = 'ws-team-0001';
/** The session's `user.id` (invented, of the §4.1.2 shape: `user-` and 24 letters or digits). */
const USER_ID = 'user-Pq4Ws7Ex2Rd9Tf6Yg1Uh3Ij8';

/** One request as the server saw it. */
interface LoggedRequest {
  path: string;
  /** `Date.now()` on arrival. */
  at: number;
  /** `Date.now()` when the answer was sent. */
  answeredAt: number;
  account?: string;
  authorized: boolean;
  /** 1 for the first request to this path, 2 for the second, … */
  attempt: number;
  status: number;
}

/** An answer the scenario forces instead of the account model's. */
interface ForcedAnswer {
  status: number;
  headers?: Record<string, string>;
}

/** What the fake chatgpt.com serves. */
interface Scenario {
  /** `_account` cookie set on the page, if any. */
  cookieAccount?: string;
  /** Accounts `accounts/check` lists, in order. The first is the personal one. */
  accounts: string[];
  /** Conversation ids each account lists. */
  listings: Record<string, string[]>;
  /** Conversation ids each account can read (default: its listing). */
  owners?: Record<string, string[]>;
  /** The session has no access token. */
  noToken?: boolean;
  /** Override for the `n`-th conversation read (counted from 1), or for listings. */
  force?: (req: {
    path: string;
    detailIndex: number;
    listing: boolean;
  }) => ForcedAnswer | undefined;
}

function conversationBody(id: string): string {
  const msg = (mid: string, role: string, text: string, t: number) => ({
    id: mid,
    author: { role },
    content: { content_type: 'text', parts: [text] },
    create_time: t,
    recipient: 'all',
    metadata: {},
  });
  return JSON.stringify({
    title: `Invented ${id}`,
    create_time: 1790000000,
    update_time: 1790000100,
    current_node: 'm2',
    default_model_slug: 'gpt-5',
    mapping: {
      m1: {
        id: 'm1',
        parent: null,
        children: ['m2'],
        message: msg('m1', 'user', `ask ${id}`, 1790000000),
      },
      m2: {
        id: 'm2',
        parent: 'm1',
        children: [],
        message: msg('m2', 'assistant', `answer ${id}`, 1790000050),
      },
    },
  });
}

/** The provider's API, as opposed to the page and what the browser fetches for it. */
function isApiPath(path: string): boolean {
  return path.startsWith('/api/') || path.startsWith('/backend-api/');
}

class FakeChatGpt {
  private server!: Server;
  origin = '';
  log: LoggedRequest[] = [];
  inFlight = 0;
  maxInFlight = 0;
  scenario: Scenario = { accounts: [PERSONAL], listings: {} };
  private detailCount = 0;
  private attempts = new Map<string, number>();

  async start(): Promise<void> {
    this.server = createServer((req, res) => this.handle(req, res));
    await new Promise<void>(resolve => this.server.listen(0, '127.0.0.1', resolve));
    this.origin = `http://127.0.0.1:${(this.server.address() as AddressInfo).port}`;
  }

  async stop(): Promise<void> {
    await new Promise<void>(resolve => this.server.close(() => resolve()));
  }

  reset(scenario: Scenario): void {
    this.scenario = scenario;
    this.log = [];
    this.inFlight = 0;
    this.maxInFlight = 0;
    this.detailCount = 0;
    this.attempts.clear();
  }

  /** Requests to the provider's API (not the page, not its favicon). */
  apiRequests(): LoggedRequest[] {
    return this.log.filter(r => isApiPath(r.path));
  }

  detailRequests(): LoggedRequest[] {
    return this.log.filter(r => r.path.startsWith('/backend-api/conversation/'));
  }

  private handle(req: IncomingMessage, res: ServerResponse): void {
    const at = Date.now();
    const url = new URL(req.url ?? '/', this.origin);
    const attempt = (this.attempts.get(url.pathname + url.search) ?? 0) + 1;
    this.attempts.set(url.pathname + url.search, attempt);
    const headerAccount = req.headers['chatgpt-account-id'];
    const entry: LoggedRequest = {
      path: url.pathname,
      at,
      answeredAt: 0,
      account: typeof headerAccount === 'string' ? headerAccount : undefined,
      authorized: req.headers.authorization === 'Bearer test-access-token',
      attempt,
      status: 0,
    };
    const api = isApiPath(url.pathname);
    if (api) {
      this.log.push(entry);
      this.inFlight++;
      this.maxInFlight = Math.max(this.maxInFlight, this.inFlight);
    }
    const answer = this.answer(url, entry);
    // Some latency, so overlapping requests would be seen in flight together.
    setTimeout(() => {
      if (api) this.inFlight--;
      entry.status = answer.status;
      entry.answeredAt = Date.now();
      res.writeHead(answer.status, answer.headers).end(answer.body);
    }, 30);
  }

  private answer(
    url: URL,
    entry: LoggedRequest,
  ): { status: number; headers: Record<string, string>; body: string } {
    const json = (body: unknown, status = 200) => ({
      status,
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    });
    const s = this.scenario;
    if (url.pathname === '/') {
      const headers: Record<string, string> = { 'Content-Type': 'text/html' };
      if (s.cookieAccount) headers['Set-Cookie'] = `_account=${s.cookieAccount}; Path=/`;
      return { status: 200, headers, body: '<!doctype html><title>ChatGPT</title><main></main>' };
    }
    if (url.pathname === '/api/auth/session') {
      return json({
        user: { email: 'pat.example@example.test', id: USER_ID },
        ...(s.noToken ? {} : { accessToken: 'test-access-token' }),
      });
    }
    if (!entry.authorized) return json({ detail: 'Unauthorized' }, 401);
    const listing = url.pathname === '/backend-api/conversations';
    const detail = url.pathname.startsWith('/backend-api/conversation/');
    const detailIndex = detail ? ++this.detailCount : 0;
    const forced = s.force?.({ path: url.pathname, detailIndex, listing });
    if (forced) {
      return { status: forced.status, headers: forced.headers ?? {}, body: 'refused' };
    }
    if (url.pathname === '/backend-api/accounts/check/v4-2023-04-27') {
      const accounts: Record<string, unknown> = {};
      s.accounts.forEach((id, i) => {
        accounts[i === 0 ? 'default' : id] = {
          account: { account_id: id, structure: i === 0 ? 'personal' : 'workspace' },
        };
      });
      return json({ accounts, account_ordering: s.accounts });
    }
    if (listing) {
      // Without the header the listing answers for the cookie's account.
      const account = entry.account ?? s.cookieAccount ?? s.accounts[0];
      const ids = url.searchParams.get('is_archived') === 'true' ? [] : (s.listings[account] ?? []);
      return json({
        items: ids.map((id, i) => ({
          id,
          title: `Invented ${id}`,
          create_time: 1790000000 + i,
          update_time: 1790000100 + i,
        })),
        total: ids.length,
        limit: 100,
        offset: 0,
      });
    }
    if (detail) {
      // Without the header a read resolves to the personal account.
      const account = entry.account ?? s.accounts[0];
      const id = decodeURIComponent(url.pathname.slice('/backend-api/conversation/'.length));
      const readable = (s.owners ?? s.listings)[account] ?? [];
      return readable.includes(id)
        ? {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
            body: conversationBody(id),
          }
        : json({ detail: 'Conversation not found' }, 404);
    }
    return json({ detail: 'Not found' }, 404);
  }
}

/** The real adapter, with its page-scraping entry points counted. */
class CountingChatGptAdapter extends ChatGptAdapter {
  scrapes = 0;
  override async listThreads(frame: Frame, options?: ListChatsOptions) {
    this.scrapes++;
    return super.listThreads(frame, options);
  }
  override async openConversation(frame: Frame, conversationId: string): Promise<void> {
    this.scrapes++;
    return super.openConversation(frame, conversationId);
  }
}

/** Gaps between the starts of consecutive requests to the API. */
function startGaps(requests: LoggedRequest[]): number[] {
  return requests.slice(1).map((r, i) => r.at - requests[i].at);
}

const PERSONAL_SIX = ['conv-0001', 'conv-0002', 'conv-0003', 'conv-0004', 'conv-0005', 'conv-0006'];

test.describe('paced ChatGPT reads (real Chromium, real HTTP)', () => {
  let server: FakeChatGpt;
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;

  test.beforeAll(async () => {
    server = new FakeChatGpt();
    await server.start();
    browser = await launchTestBrowser();
  });

  test.afterAll(async () => {
    await browser?.close();
    await server?.stop();
  });

  test.beforeEach(async () => {
    context = await browser.newContext();
    page = await context.newPage();
  });

  test.afterEach(async () => {
    await context?.close();
  });

  /**
   * One sweep of one host session, as the CLI drives it (§5): the first
   * listing page names the contexts, every page of every context (archived
   * too) is listed, then each listed conversation is read in its own
   * request under the first context that listed it, with the others to
   * retry a 404 under. A throttle stop ends the listing; the reads after it
   * come back deferred, as the host answers them.
   */
  async function sweep(s: SyncSession): Promise<{
    threads: BackfillThread[];
    failures: ReadFailure[];
    deferred: string[];
    throttleStop?: ThrottleStop;
    listingSource: EnvelopePage['listingSource'];
    listed: string[];
  }> {
    const contextsOf = new Map<string, string[]>();
    const record = (page: EnvelopePage) => {
      for (const item of page.items) {
        const known = contextsOf.get(item.id) ?? [];
        if (!known.includes(item.accountContext)) known.push(item.accountContext);
        contextsOf.set(item.id, known);
      }
    };
    const first = await listEnvelopePage(s, {});
    record(first);
    let throttleStop = first.throttleStop;
    let listingSource = first.listingSource;
    const follow = async (page: EnvelopePage, context: string, archived: boolean) => {
      for (let p = page; !p.end && p.nextPageCursor !== undefined && !throttleStop; ) {
        p = await listEnvelopePage(s, { context, archived, pageCursor: p.nextPageCursor });
        record(p);
        throttleStop = p.throttleStop;
      }
    };
    const contexts = first.contexts ?? [];
    for (const [i, context] of contexts.entries()) {
      for (const archived of [false, true]) {
        if (throttleStop) break;
        if (i === 0 && !archived) {
          await follow(first, context, false);
          continue;
        }
        const page = await listEnvelopePage(s, { context, archived });
        record(page);
        throttleStop = page.throttleStop;
        listingSource = page.listingSource;
        await follow(page, context, archived);
      }
    }
    const threads: BackfillThread[] = [];
    const failures: ReadFailure[] = [];
    const deferred: string[] = [];
    if (!throttleStop) {
      for (const [id, [accountContext, ...otherContexts]] of contextsOf) {
        const read = await fetchConversationReads(s, [{ id, accountContext, otherContexts }]);
        threads.push(...read.threads);
        failures.push(...read.failures);
        deferred.push(...read.deferred);
        throttleStop = read.throttleStop ?? throttleStop;
      }
    }
    return {
      threads,
      failures,
      deferred,
      throttleStop,
      listingSource,
      listed: [...contextsOf.keys()],
    };
  }

  /** Serve `scenario`, open the page and sweep it in one host session. */
  async function run(scenario: Scenario, overrides: Partial<BackfillContext> = {}) {
    server.reset(scenario);
    await page.goto(`${server.origin}/`);
    server.reset(scenario);
    const adapter = new CountingChatGptAdapter();
    const logins: string[] = [];
    const lines: string[] = [];
    const ctx: BackfillContext = {
      frame: page.mainFrame(),
      page,
      adapter,
      checkLogin: async (): Promise<LoginStatus> => {
        logins.push('checked');
        return { status: 'authenticated' };
      },
      log: line => lines.push(line),
      requestSpacingMs: SPACING_MS,
      pacing: { backoffBaseMs: 100, backoffCapMs: 2000, retryJitterMs: 50 },
      ...overrides,
    };
    const startedAt = Date.now();
    const result = await sweep(new SyncSession(ctx, 'chatgpt'));
    return { result, adapter, logins, lines, elapsed: Date.now() - startedAt };
  }

  const personalOnly = (force?: Scenario['force']): Scenario => ({
    accounts: [PERSONAL],
    listings: { [PERSONAL]: PERSONAL_SIX },
    force,
  });

  /** Answer the `n`-th conversation read with `answer`, everything else normally. */
  const onDetail =
    (n: number, answer: ForcedAnswer): Scenario['force'] =>
    req =>
      req.detailIndex === n ? answer : undefined;

  test('chatgpt_reads_paced_and_honour_retry_after', async () => {
    test.setTimeout(120_000);

    // --- Negative control: a server that never throttles.
    const calm = await run(personalOnly());
    expect(calm.result.threads.map(t => t.id).sort()).toEqual(PERSONAL_SIX);
    expect(calm.result.failures).toEqual([]);
    expect(calm.result.deferred).toEqual([]);
    expect(calm.result.throttleStop).toBeUndefined();
    expect(calm.result.listingSource).toBe('api');
    // session, accounts/check, two listing pages (archived too), six reads.
    const calmRequests = server.apiRequests();
    expect(calmRequests.length).toBe(10);
    // No wait beyond the spacing (at most 1.5 × spacing each, plus slack).
    expect(calm.elapsed).toBeLessThan(1.5 * calmRequests.length * SPACING_MS + 2000);

    // --- Case 1: the fourth read is answered 429 with Retry-After: 1.
    for (const retryAfter of [1, 4]) {
      const r = await run(
        personalOnly(onDetail(4, { status: 429, headers: { 'Retry-After': String(retryAfter) } })),
      );
      expect(r.result.threads.map(t => t.id).sort()).toEqual(PERSONAL_SIX);
      expect(r.result.failures).toEqual([]);
      expect(r.result.deferred).toEqual([]);
      expect(r.result.throttleStop).toBeUndefined();
      expect(r.adapter.scrapes).toBe(0);

      const requests = server.apiRequests();
      // The ten of the control, and one retry.
      expect(requests.length).toBe(11);
      expect(server.maxInFlight).toBe(1);
      const gaps = startGaps(requests);
      expect(gaps.length).toBe(10);
      for (const gap of gaps) expect(gap).toBeGreaterThanOrEqual(SPACING_MS - CLOCK_SLACK_MS);
      const details = server.detailRequests();
      const refused = details.find(d => d.status === 429);
      expect(refused).toBeDefined();
      const retry = details.find(d => d.path === refused!.path && d.attempt === 2);
      expect(retry).toBeDefined();
      expect(retry!.at - refused!.answeredAt).toBeGreaterThanOrEqual(
        retryAfter * 1000 - CLOCK_SLACK_MS,
      );
      for (const id of PERSONAL_SIX) {
        const reads = details.filter(d => d.path.endsWith(`/${id}`));
        expect(reads.length).toBeLessThanOrEqual(MAX_ATTEMPTS);
        expect(reads.every(d => d.account === PERSONAL)).toBe(true);
      }
    }
  });

  test('a Retry-After above the ceiling ends the call as throttled and defers the rest', async () => {
    test.setTimeout(30_000);
    const r = await run(
      personalOnly(onDetail(4, { status: 429, headers: { 'Retry-After': '3600' } })),
    );
    expect(r.result.throttleStop).toEqual({ status: 429, retryAfterSecs: 3600 });
    const details = server.detailRequests();
    expect(details.length).toBe(4);
    const refusedId = details[3].path.split('/').pop()!;
    // The refused read leaves its row as it was: deferred, not a failure
    // (Chat-History-Sync-State.md §5.5), like the two never sent.
    expect(r.result.failures).toEqual([]);
    expect(r.result.threads.length).toBe(3);
    const read = new Set(r.result.threads.map(t => t.id));
    expect(r.result.deferred.sort()).toEqual(PERSONAL_SIX.filter(id => !read.has(id)));
    expect(r.result.deferred).toContain(refusedId);
    expect(r.result.deferred.length).toBe(3);
    // Nothing after the refusal, and no hour-long sleep.
    expect(server.log[server.log.length - 1].status).toBe(429);
    expect(r.elapsed).toBeLessThan(10_000);
    expect(r.adapter.scrapes).toBe(0);
  });

  test('a 403 after a 429 stops the call: no request after the 403', async () => {
    test.setTimeout(30_000);
    const r = await run(
      personalOnly(req =>
        req.detailIndex === 4
          ? { status: 429 }
          : req.detailIndex === 5
            ? { status: 403 }
            : undefined,
      ),
    );
    expect(r.result.throttleStop).toEqual({ status: 403 });
    const details = server.detailRequests();
    // The fifth read is the retry of the fourth conversation.
    expect(details.length).toBe(5);
    expect(details[4].path).toBe(details[3].path);
    const after403 = server.log.slice(server.log.findIndex(e => e.status === 403) + 1);
    expect(after403.length).toBe(0);
    const refusedId = details[3].path.split('/').pop()!;
    // The 403 the stop came from is deferred too (§5.5).
    expect(r.result.failures).toEqual([]);
    expect(r.result.deferred).toContain(refusedId);
    expect(r.result.deferred.length).toBe(3);
  });

  test('a listing still answered 429 on its last attempt stops as throttled without scraping', async () => {
    test.setTimeout(60_000);
    const r = await run(personalOnly(req => (req.listing ? { status: 429 } : undefined)));
    expect(r.result.throttleStop).toEqual({ status: 429 });
    expect(r.result.listed).toEqual([]);
    expect(r.result.threads).toEqual([]);
    expect(r.result.deferred).toEqual([]);
    expect(r.result.listingSource).toBe('api');
    const listings = server.log.filter(e => e.path === '/backend-api/conversations');
    expect(listings.length).toBe(MAX_ATTEMPTS);
    expect(listings.every(e => e.status === 429)).toBe(true);
    expect(server.detailRequests().length).toBe(0);
    expect(server.log[server.log.length - 1].path).toBe('/backend-api/conversations');
    // No login re-check (which precedes a scrape), and no page opened.
    expect(r.logins).toEqual([]);
    expect(r.adapter.scrapes).toBe(0);
  });

  test('chatgpt_detail_uses_listing_account', async () => {
    test.setTimeout(60_000);
    const teamIds = ['conv-team-0001', 'conv-team-0002', 'conv-team-0003'];
    const r = await run({
      cookieAccount: TEAM,
      accounts: [PERSONAL, TEAM],
      listings: { [TEAM]: teamIds, [PERSONAL]: ['conv-pers-0001'] },
    });
    expect(r.result.failures).toEqual([]);
    expect(r.result.threads.map(t => t.id).sort()).toEqual([...teamIds, 'conv-pers-0001'].sort());
    const details = server.detailRequests();
    expect(details.length).toBe(4);
    for (const id of teamIds) {
      expect(details.filter(d => d.path.endsWith(`/${id}`)).map(d => d.account)).toEqual([TEAM]);
    }
    expect(details.filter(d => d.path.endsWith('/conv-pers-0001')).map(d => d.account)).toEqual([
      PERSONAL,
    ]);
    // Both contexts were listed explicitly, and nothing without the header.
    const listings = server.log.filter(e => e.path === '/backend-api/conversations');
    expect(new Set(listings.map(e => e.account))).toEqual(new Set([TEAM, PERSONAL]));
    expect(server.apiRequests().every(e => e.path === '/api/auth/session' || e.authorized)).toBe(
      true,
    );
    // Nothing is logged with a conversation id.
    expect(r.lines.join('\n')).not.toContain('conv-');

    // --- Negative control 1: a personal-only account.
    const personal = await run({
      accounts: [PERSONAL],
      listings: { [PERSONAL]: ['conv-pers-0001', 'conv-pers-0002'] },
    });
    expect(personal.result.failures).toEqual([]);
    expect(personal.result.threads.length).toBe(2);
    expect(server.detailRequests().map(d => d.account)).toEqual([PERSONAL, PERSONAL]);

    // --- Negative control 2: a 404 under the listing's context is retried
    // once under the other context that listed the id; a conversation only
    // one context listed fails, naming that context.
    const shared = await run({
      cookieAccount: TEAM,
      accounts: [PERSONAL, TEAM],
      listings: {
        [TEAM]: ['conv-shared-0001', 'conv-gone-0001'],
        [PERSONAL]: ['conv-shared-0001'],
      },
      owners: { [TEAM]: [], [PERSONAL]: ['conv-shared-0001'] },
    });
    expect(shared.result.threads.map(t => t.id)).toEqual(['conv-shared-0001']);
    expect(shared.result.threads[0].workspaceId).toBe(PERSONAL);
    expect(shared.result.failures).toEqual([
      {
        id: 'conv-gone-0001',
        status: 404,
        kind: 'not-found',
        error: 'HTTP 404',
        accountContext: TEAM,
      },
    ]);
    expect(
      server
        .detailRequests()
        .map(d => [d.path.split('/').pop(), d.account, d.status])
        .sort(),
    ).toEqual(
      [
        ['conv-gone-0001', TEAM, 404],
        ['conv-shared-0001', PERSONAL, 200],
        ['conv-shared-0001', TEAM, 404],
      ].sort(),
    );
  });

  test('no conversation request is sent without the session token', async () => {
    test.setTimeout(30_000);
    const failure = await run(
      { ...personalOnly(), noToken: true },
      { checkLogin: async () => ({ status: 'not_authenticated' }) },
    ).then(
      () => undefined,
      (e: unknown) => e,
    );
    expect(failure).toBeInstanceOf(BackfillNotAuthenticatedError);
    // Only the session endpoint: once for the account id, and once more for
    // the token of the first listing request, since the page keeps only a
    // session that has a token.
    expect(server.apiRequests().map(e => e.path)).toEqual([
      '/api/auth/session',
      '/api/auth/session',
    ]);
  });
});
