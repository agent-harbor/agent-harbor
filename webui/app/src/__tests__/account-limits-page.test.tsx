/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Account-Limits-Dashboard AL5 — the `/portal/account-limits` route's data
 * flow: the sign-in notice on `401 data-auth-required`, the live stream, the
 * 60 s polling fallback and reopening a stream the browser gave up on; (AL11b)
 * the Refresh buttons: the POST with `X-AH-Requested-With: webui`, the
 * outcome from the stream, a `409` backoff and a server with no scheduler; and
 * (AL7) the card a `#<account_id>` fragment names; and (AL28) the default
 * 5h underutilization order and the sort choice kept in `localStorage`; and
 * (AL25/AL26) a stale refresh the daemon starts on its own, followed live
 * from `refresh_started` to the new reading.
 *
 * The real route, view model, component and REST client run in jsdom; only
 * the two browser boundaries are replaced. Mock justification: `fetch` is a
 * fake answering `GET /api/v1/account-limits` and the refresh POSTs (scripted
 * per test, since a 202, a 409 and a 503 are what the page must react to), and
 * `EventSource` (which jsdom does not implement) is a fake the test drives,
 * because what is under test is how the page reacts to a stream that
 * delivers, drops or is refused, and
 * to the passage of 60 s — states a real server cannot be made to produce on
 * cue, and time a unit test cannot wait out. jsdom lays nothing out, so the
 * AL7 fragment test records `scrollIntoView` calls rather than scrolling;
 * and (OB7) that each sealed coding-plan account renders its own row with
 * its provider's label; and (AL41) the hub's view: the view line from the
 * snapshot, the fallback banner on a `view` event and the hub's line again,
 * `device_status_updated` re-reading the account it names, and a refresh's
 * outcome waiting for `refresh_pushed`. The one-account read is answered by
 * the same fake `fetch`.
 * The real server, stream and sign-in are exercised end to end by
 * `webui/e2e-tests/tests/portal/e2e_webui_account_limits_dashboard.spec.ts`.
 * Every account name and device id is an invented fixture.
 */

import { MetaProvider } from '@solidjs/meta';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  AccountLimitWindow,
  AccountLimits,
  AccountLimitsList,
} from '@agent-harbor/rest-client';

import { DATA_AUTH_REQUIRED_PROBLEM } from '../lib/chat-history-access';
import PortalAccountLimitsPage from '../routes/portal/account-limits';

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const POLL_MS = 60_000;

function window(overrides: Partial<AccountLimitWindow> = {}): AccountLimitWindow {
  const now = Date.now();
  return {
    window_kind: 'rolling_5h',
    scope: '',
    label: null,
    used_percent: 40,
    used: null,
    limit_value: null,
    unit: null,
    status: 'ok',
    reset_at_ms: now + 30 * MINUTE,
    window_seconds: 18_000,
    observed_at_ms: now - MINUTE,
    freshness: 'fresh',
    source: 'proxy_header',
    source_detail: null,
    device_id: 'device-al5-fixture',
    ...overrides,
  };
}

function account(): AccountLimits {
  return {
    account_id: 'claude:work-a',
    agent: 'claude',
    name: 'work-a',
    limit_provider: 'anthropic',
    plan_tier: null,
    signed_in: 'signed_in',
    availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
    windows: [window()],
    credentials: [],
    collectors: [],
    no_limit_source: false,
  };
}

function list(): AccountLimitsList {
  return { now_ms: Date.now(), accounts: [account()] };
}

function json(status: number, body: unknown, type = 'application/json'): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'content-type': type } });
}

/** A fake `EventSource` the test drives; see the module documentation. */
class FakeEventSource {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;
  static instances: FakeEventSource[] = [];

  readonly url: string;
  readyState = FakeEventSource.CONNECTING;
  onerror: ((event: Event) => void) | null = null;
  private readonly listeners = new Map<string, Array<(event: Event) => void>>();

  constructor(url: string) {
    this.url = url;
    FakeEventSource.instances.push(this);
  }

  addEventListener(type: string, listener: (event: Event) => void): void {
    this.listeners.set(type, [...(this.listeners.get(type) ?? []), listener]);
  }

  close(): void {
    this.readyState = FakeEventSource.CLOSED;
  }

  /** The server sends an event. */
  emit(type: string, data: unknown): void {
    this.readyState = FakeEventSource.OPEN;
    const event = new MessageEvent(type, { data: JSON.stringify(data) });
    for (const listener of this.listeners.get(type) ?? []) listener(event);
  }

  /** The connection fails; `giveUp` is the browser not retrying (a refused stream). */
  fail(giveUp: boolean): void {
    this.readyState = giveUp ? FakeEventSource.CLOSED : FakeEventSource.CONNECTING;
    const event = new Event('error');
    this.onerror?.(event);
    for (const listener of this.listeners.get('error') ?? []) listener(event);
  }
}

let listCalls = 0;
let answer: () => Response;
/** The refresh POSTs the page sent (AL11b), with their `X-AH-Requested-With`. */
let refreshPosts: Array<{ path: string; requestedWith: string | null }> = [];
let refreshAnswer: () => Response;
/** The one-account reads the page made (AL41: `device_status_updated`), by path. */
let accountReads: string[] = [];
/** The answer to a one-account read; `404` unless a test scripts one. */
let accountAnswer: (path: string) => Response | Promise<Response>;

/** Let the page's promise chains (fetch, JSON, `.then`) settle. */
async function settle(): Promise<void> {
  for (let i = 0; i < 20; i += 1) await Promise.resolve();
  await vi.advanceTimersByTimeAsync(0);
}

/** Render the route at `path` (which may carry a `#<account_id>` fragment). */
function renderPage(path = '/'): void {
  const history = createMemoryHistory();
  history.set({ value: path });
  render(() => (
    <MemoryRouter history={history}>
      <Route
        path="/"
        component={() => (
          <MetaProvider>
            <PortalAccountLimitsPage />
          </MetaProvider>
        )}
      />
    </MemoryRouter>
  ));
}

function liveLabel(): string {
  return screen.getByTestId('account-limits-live').textContent ?? '';
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
  FakeEventSource.instances = [];
  listCalls = 0;
  answer = () => json(200, list());
  vi.stubGlobal('EventSource', FakeEventSource);
  refreshPosts = [];
  refreshAnswer = () => json(503, { type: 'about:blank', title: 'no scheduler', status: 503 });
  accountReads = [];
  accountAnswer = () => json(404, { type: 'about:blank', title: 'not found', status: 404 });
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const request =
        input instanceof Request
          ? input
          : new Request(new URL(String(input), 'http://localhost'), init);
      const path = new URL(request.url, 'http://localhost').pathname;
      if (path.endsWith('/refresh') && request.method === 'POST') {
        refreshPosts.push({ path, requestedWith: request.headers.get('x-ah-requested-with') });
        return refreshAnswer();
      }
      if (path.startsWith('/api/v1/account-limits/') && request.method === 'GET') {
        accountReads.push(path);
        return accountAnswer(path);
      }
      if (path !== '/api/v1/account-limits') {
        return json(404, { type: 'about:blank', title: 'not found', status: 404 });
      }
      listCalls += 1;
      return answer();
    }),
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe('the account limits page', () => {
  it('shows the sign-in notice on 401 data-auth-required, and opens no stream and no poll', async () => {
    answer = () =>
      json(
        401,
        { type: DATA_AUTH_REQUIRED_PROBLEM, title: 'Sign in required', status: 401 },
        'application/problem+json',
      );
    renderPage();
    await settle();

    const notice = screen.getByTestId('account-limits-sign-in-required');
    expect(notice.textContent).toContain('ah webui --open');
    expect(screen.queryByTestId('account-limits-dashboard')).toBeNull();
    expect(FakeEventSource.instances).toHaveLength(0);

    await vi.advanceTimersByTimeAsync(3 * POLL_MS);
    expect(listCalls).toBe(1);
  });

  it('polls every 60 s while the stream is down, and reopens a stream the browser gave up on', async () => {
    renderPage();
    await settle();
    expect(listCalls).toBe(1);
    expect(FakeEventSource.instances).toHaveLength(1);
    const first = FakeEventSource.instances[0]!;
    expect(new URL(first.url, 'http://localhost').pathname).toBe('/api/v1/account-limits/events');

    first.emit('snapshot', list());
    await settle();
    expect(liveLabel()).toContain('Live');

    // The daemon refuses the reconnect (e.g. while it restarts): the browser
    // gives up on this stream, and the page falls back to polling.
    first.fail(true);
    await settle();
    expect(liveLabel()).toContain('Updating every 60 s');

    await vi.advanceTimersByTimeAsync(POLL_MS - 1);
    expect(listCalls).toBe(1);
    await vi.advanceTimersByTimeAsync(1);
    await settle();
    expect(listCalls).toBe(2);
    // The poll succeeded, so the daemon answers again: a new stream is opened.
    expect(FakeEventSource.instances).toHaveLength(2);
    const second = FakeEventSource.instances[1]!;

    second.emit('window_updated', {
      account_id: 'claude:work-a',
      availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
      window: window({ used_percent: 95, status: 'warning', observed_at_ms: Date.now() }),
      now_ms: Date.now(),
    });
    await settle();
    expect(liveLabel()).toContain('Live');
    expect(screen.getByTestId('limit-window-claude-work-a-rolling_5h--percent').textContent).toBe(
      '95%',
    );

    // Live again: no more polling.
    await vi.advanceTimersByTimeAsync(3 * POLL_MS);
    expect(listCalls).toBe(2);
  });

  it('keeps a stream the browser is retrying, and stops polling once it delivers again', async () => {
    renderPage();
    await settle();
    const stream = FakeEventSource.instances[0]!;
    stream.emit('snapshot', list());
    await settle();

    stream.fail(false);
    await settle();
    expect(liveLabel()).toContain('Updating every 60 s');
    await vi.advanceTimersByTimeAsync(POLL_MS);
    await settle();
    expect(listCalls).toBe(2);
    // Still retrying: no second stream.
    expect(FakeEventSource.instances).toHaveLength(1);

    stream.emit('snapshot', list());
    await settle();
    expect(liveLabel()).toContain('Live');
    await vi.advanceTimersByTimeAsync(3 * POLL_MS);
    expect(listCalls).toBe(2);
  });

  it('turns a 401 during polling into the sign-in notice and stops polling', async () => {
    renderPage();
    await settle();
    FakeEventSource.instances[0]!.fail(true);
    await settle();

    answer = () =>
      json(
        401,
        { type: DATA_AUTH_REQUIRED_PROBLEM, title: 'Sign in required', status: 401 },
        'application/problem+json',
      );
    await vi.advanceTimersByTimeAsync(POLL_MS);
    await settle();
    expect(listCalls).toBe(2);
    expect(screen.getByTestId('account-limits-sign-in-required')).toBeTruthy();
    expect(screen.queryByTestId('account-limits-dashboard')).toBeNull();
    expect(FakeEventSource.instances).toHaveLength(1);

    await vi.advanceTimersByTimeAsync(3 * POLL_MS);
    expect(listCalls).toBe(2);
  });

  it('opens in the 5h underutilization order and keeps the chosen order across visits (AL28)', async () => {
    const key = 'agent-harbor.account-limits.sort';
    globalThis.localStorage.removeItem(key);
    try {
      answer = () =>
        json(200, {
          now_ms: Date.now(),
          accounts: [
            // 40 % half an hour before its reset: well behind its pace.
            account(),
            // 90 % of the same window: ahead of it, so listed after work-a
            // in the default order, though first by name.
            {
              ...account(),
              account_id: 'claude:a-busy',
              name: 'a-busy',
              windows: [window({ used_percent: 90 })],
            },
          ],
        });
      renderPage();
      await settle();
      const order = () =>
        [...document.querySelectorAll('[data-testid^="account-limits-card-"]')].map(row =>
          row.getAttribute('data-account-id'),
        );
      const select = screen.getByTestId('account-limits-sort') as HTMLSelectElement;
      expect(select.value).toBe('underutilization');
      expect(order()).toEqual(['claude:work-a', 'claude:a-busy']);

      // Choosing an order applies it and saves it in the browser.
      select.value = 'alphabetical';
      select.dispatchEvent(new Event('change', { bubbles: true }));
      await settle();
      expect(order()).toEqual(['claude:a-busy', 'claude:work-a']);
      expect(globalThis.localStorage.getItem(key)).toBe('alphabetical');

      // A new visit opens in the saved order.
      cleanup();
      renderPage();
      await settle();
      expect((screen.getByTestId('account-limits-sort') as HTMLSelectElement).value).toBe(
        'alphabetical',
      );
      expect(order()).toEqual(['claude:a-busy', 'claude:work-a']);

      // A value this page does not know opens in the default order.
      cleanup();
      globalThis.localStorage.setItem(key, 'by-colour');
      renderPage();
      await settle();
      expect((screen.getByTestId('account-limits-sort') as HTMLSelectElement).value).toBe(
        'underutilization',
      );
    } finally {
      globalThis.localStorage.removeItem(key);
    }
  });

  it('marks and scrolls to the card a `#<account_id>` fragment names (AL7)', async () => {
    // jsdom lays nothing out and has no `scrollIntoView`; the spy records
    // which element the page asked the browser to bring into view.
    const scrolled: Element[] = [];
    const original = Element.prototype.scrollIntoView;
    Element.prototype.scrollIntoView = function (this: Element) {
      scrolled.push(this);
    };
    try {
      answer = () =>
        json(200, {
          now_ms: Date.now(),
          accounts: [account(), { ...account(), account_id: 'claude:work-b', name: 'work-b' }],
        });
      renderPage('/#claude%3Awork-b');
      await settle();

      const target = screen.getByTestId('account-limits-card-claude-work-b');
      expect(target.id).toBe('claude:work-b');
      expect(target.getAttribute('data-focused')).toBe('true');
      expect(
        screen.getByTestId('account-limits-card-claude-work-a').getAttribute('data-focused'),
      ).toBeNull();
      expect(scrolled).toEqual([target]);
      expect(document.activeElement).toBe(target);

      // The one-second ticks re-render the page; it does not scroll again.
      await vi.advanceTimersByTimeAsync(3_000);
      await settle();
      expect(scrolled).toHaveLength(1);
    } finally {
      Element.prototype.scrollIntoView = original;
    }
  });

  it("focuses the fragment's card where the browser has no `scrollIntoView` (AL7)", async () => {
    // jsdom has no `Element.prototype.scrollIntoView`: the page's queued
    // scroll used to throw from its microtask (an unhandled error that failed
    // the run). It must skip the scroll and still focus the card.
    expect(typeof Element.prototype.scrollIntoView).not.toBe('function');
    const errors: unknown[] = [];
    const onWindowError = (event: ErrorEvent) => errors.push(event.error);
    const onProcessError = (error: unknown) => errors.push(error);
    document.defaultView!.addEventListener('error', onWindowError);
    process.on('uncaughtException', onProcessError);
    try {
      answer = () =>
        json(200, {
          now_ms: Date.now(),
          accounts: [account(), { ...account(), account_id: 'claude:work-b', name: 'work-b' }],
        });
      renderPage('/#claude%3Awork-b');
      await settle();

      const target = screen.getByTestId('account-limits-card-claude-work-b');
      expect(target.getAttribute('data-focused')).toBe('true');
      expect(document.activeElement).toBe(target);
      expect(errors).toEqual([]);
    } finally {
      document.defaultView!.removeEventListener('error', onWindowError);
      process.off('uncaughtException', onProcessError);
    }
  });

  it('refreshes a card: posts with the WebUI header, follows the stream, words a 409 (AL11b)', async () => {
    renderPage();
    await settle();
    const stream = FakeEventSource.instances[0]!;
    stream.emit('snapshot', list());
    await settle();

    // The button is in the row's detail (AL28).
    screen.getByTestId('account-limits-toggle-claude-work-a').click();
    const button = screen.getByRole('button', { name: 'Refresh limits of work-a (claude)' });
    const line = screen.getByTestId('account-limits-refresh-status-claude-work-a');
    refreshAnswer = () => json(202, { refresh_id: 'r-1', accounts: ['claude:work-a'] });
    button.click();
    await settle();
    expect(refreshPosts).toEqual([
      { path: '/api/v1/account-limits/claude%3Awork-a/refresh', requestedWith: 'webui' },
    ]);
    expect(button.getAttribute('aria-disabled')).toBe('true');
    expect(line.textContent).toBe('Refreshing…');
    // Pressing it again while it runs sends nothing.
    button.click();
    await settle();
    expect(refreshPosts).toHaveLength(1);

    stream.emit('refresh_started', {
      refresh_id: 'r-1',
      account_id: 'claude:work-a',
      now_ms: Date.now(),
    });
    stream.emit('refresh_finished', {
      refresh_id: 'r-1',
      account_id: 'claude:work-a',
      outcome: 'ok',
      collector: 'anthropic.oauth_usage',
      windows: 4,
      now_ms: Date.now(),
    });
    await settle();
    expect(button.hasAttribute('aria-disabled')).toBe(false);
    expect(line.textContent).toBe('Refreshed from the provider API (4 windows)');

    // The next press is refused: backing off, with the time it ends.
    const until = new Date(Date.now() + 2 * 60 * MINUTE);
    refreshAnswer = () => json(409, { reason: 'backoff', until_ms: until.getTime() });
    button.click();
    await settle();
    expect(refreshPosts).toHaveLength(2);
    const clock = `${String(until.getHours()).padStart(2, '0')}:${String(until.getMinutes()).padStart(2, '0')}`;
    expect(line.textContent).toContain('Backing off until');
    expect(line.textContent).toContain(clock);
    expect(button.getAttribute('aria-disabled')).toBe('true');
    // The card is the same element throughout.
    expect(screen.getByTestId('account-limits-refresh-claude-work-a')).toBe(button);
  });

  it("follows the daemon's own stale refresh: Refreshing…, then the new reading (AL25/AL26)", async () => {
    const stale = Date.now() - 2 * 60 * MINUTE;
    const staleList = (): AccountLimitsList => ({
      now_ms: Date.now(),
      accounts: [
        {
          ...account(),
          windows: [window({ observed_at_ms: stale, freshness: 'stale' })],
        },
      ],
    });
    answer = () => json(200, staleList());
    renderPage();
    await settle();
    const stream = FakeEventSource.instances[0]!;
    stream.emit('snapshot', staleList());
    await settle();
    const liveness = screen.getByTestId('account-limits-liveness-claude-work-a');
    // AL44: the bar prints no percentage; its meter carries the share.
    const percent = () =>
      screen.getByTestId('account-limits-5h-claude-work-a-meter').getAttribute('aria-valuenow') ??
      '';
    expect(liveness.getAttribute('data-refreshing')).toBeNull();
    expect(liveness.getAttribute('data-freshness')).toBe('stale');
    expect(percent()).toBe('40');

    // The daemon's staleness trigger starts a refresh no POST of this page
    // asked for (spec § "In-flight refreshes"): the row says so at once.
    stream.emit('refresh_started', {
      refresh_id: 'unattended-7',
      account_id: 'claude:work-a',
      now_ms: Date.now(),
      trigger: 'stale',
      collector: 'anthropic.oauth_usage',
    });
    await settle();
    expect(liveness.getAttribute('data-refreshing')).toBe('true');
    expect(liveness.textContent).toBe('Refreshing…');
    expect(refreshPosts).toHaveLength(0);

    // The reading it took, its end, and its record.
    const finishedAt = Date.now();
    stream.emit('window_updated', {
      account_id: 'claude:work-a',
      availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
      window: window({ used_percent: 65, observed_at_ms: finishedAt, source: 'provider_api' }),
      now_ms: finishedAt,
    });
    stream.emit('refresh_finished', {
      refresh_id: 'unattended-7',
      account_id: 'claude:work-a',
      outcome: 'ok',
      collector: 'anthropic.oauth_usage',
      windows: 1,
      now_ms: finishedAt,
      trigger: 'stale',
    });
    stream.emit('refresh_recorded', {
      account_id: 'claude:work-a',
      last_refresh: {
        finished_at_ms: finishedAt,
        trigger: 'stale',
        served_by: 'anthropic.oauth_usage',
        source: 'provider_api',
        outcome: 'ok',
        windows: 1,
        fell_back: false,
        attempts: [
          {
            collector: 'anthropic.oauth_usage',
            source: 'provider_api',
            outcome: 'ok',
            called: true,
          },
        ],
      },
      now_ms: finishedAt,
    });
    await settle();
    // The same row element, no longer refreshing, with the new reading.
    expect(screen.getByTestId('account-limits-liveness-claude-work-a')).toBe(liveness);
    expect(liveness.getAttribute('data-refreshing')).toBeNull();
    expect(liveness.getAttribute('data-freshness')).toBe('fresh');
    expect(liveness.textContent).not.toContain('Refreshing');
    expect(percent()).toBe('65');
    screen.getByTestId('account-limits-toggle-claude-work-a').click();
    await settle();
    const record = screen.getByTestId('account-limits-last-refresh-claude-work-a');
    expect(record.getAttribute('data-source')).toBe('provider API');
    expect(screen.queryByTestId('account-limits-refreshing-claude-work-a')).toBeNull();
    expect(refreshPosts).toHaveLength(0);
  });

  it('refreshes all accounts and says which were skipped (AL11b)', async () => {
    renderPage();
    await settle();
    FakeEventSource.instances[0]!.emit('snapshot', list());
    await settle();
    refreshAnswer = () =>
      json(202, {
        refresh_id: 'all-1',
        accounts: [],
        skipped: [{ account_id: 'claude:work-a', reason: 'no_collector' }],
      });
    screen.getByTestId('account-limits-refresh-all').click();
    await settle();
    expect(refreshPosts).toEqual([
      { path: '/api/v1/account-limits/refresh', requestedWith: 'webui' },
    ]);
    expect(screen.getByTestId('account-limits-refresh-all-status').textContent).toBe(
      'No account could be refreshed now; 1 account not refreshed (each row says why)',
    );
    expect(screen.getByTestId('account-limits-refresh-status-claude-work-a').textContent).toBe(
      'No refresh source yet for this account',
    );
  });

  it('Refresh all: queued rows, a skipped row says why in its row, and a read row turns fresh (AL44)', async () => {
    const stale = Date.now() - 3 * HOUR;
    const staleAccount = (name: string): AccountLimits => ({
      ...account(),
      account_id: `claude:${name}`,
      name,
      windows: [window({ observed_at_ms: stale, freshness: 'stale' })],
    });
    const staleList = (): AccountLimitsList => ({
      now_ms: Date.now(),
      accounts: [staleAccount('work-a'), staleAccount('work-b')],
    });
    answer = () => json(200, staleList());
    renderPage();
    await settle();
    const stream = FakeEventSource.instances[0]!;
    stream.emit('snapshot', staleList());
    await settle();
    refreshAnswer = () =>
      json(202, {
        refresh_id: 'all-1',
        accounts: ['claude:work-a'],
        skipped: [{ account_id: 'claude:work-b', reason: 'no_collector' }],
      });
    screen.getByTestId('account-limits-refresh-all').click();
    await settle();
    // Without opening any row: the accepted account waits its turn, and the
    // skipped one says why, in its own row.
    expect(screen.getByTestId('account-limits-row-refresh-claude-work-a').textContent).toBe(
      'queued',
    );
    expect(screen.getByTestId('account-limits-row-refresh-claude-work-b').textContent).toBe(
      'Not refreshed: no refresh path',
    );
    expect(screen.getByTestId('account-limits-refresh-all-status').textContent).toBe(
      'Refreshing 1 account; 1 account not refreshed (each row says why)',
    );

    // Its turn, the reading it took, and its end: the row is fresh and the
    // note is gone; the skipped row stays stale and keeps its reason.
    const startedAt = Date.now();
    stream.emit('refresh_started', {
      refresh_id: 'all-1',
      account_id: 'claude:work-a',
      now_ms: startedAt,
    });
    await settle();
    expect(screen.queryByTestId('account-limits-row-refresh-claude-work-a')).toBeNull();
    stream.emit('window_updated', {
      account_id: 'claude:work-a',
      availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
      window: window({ used_percent: 12, observed_at_ms: startedAt, source: 'provider_api' }),
      now_ms: startedAt,
    });
    stream.emit('refresh_finished', {
      refresh_id: 'all-1',
      account_id: 'claude:work-a',
      outcome: 'ok',
      collector: 'anthropic.oauth_usage',
      windows: 1,
      now_ms: startedAt,
    });
    await settle();
    const liveness = (name: string) =>
      screen.getByTestId(`account-limits-liveness-claude-${name}`).getAttribute('data-freshness');
    expect(liveness('work-a')).toBe('fresh');
    expect(screen.queryByTestId('account-limits-row-refresh-claude-work-a')).toBeNull();
    expect(liveness('work-b')).toBe('stale');
    expect(screen.getByTestId('account-limits-row-refresh-claude-work-b').textContent).toBe(
      'Not refreshed: no refresh path',
    );
    expect(screen.getByTestId('account-limits-refresh-all-status').textContent).toBe(
      'Refreshed 1 account; 1 account not refreshed (each row says why)',
    );
  });

  it('says why a refresh failed when the server runs no scheduler (AL11b)', async () => {
    renderPage();
    await settle();
    screen.getByTestId('account-limits-refresh-claude-work-a').click();
    await settle();
    expect(screen.getByTestId('account-limits-refresh-status-claude-work-a').textContent).toBe(
      'No refresh is possible here: refresh runs in the Agent Harbor daemon',
    );
  });

  /**
   * OB7: every coding-plan account a sealed key produces renders its own row
   * in the table, under its provider's label.
   *
   * The four rows are what `ah accounts add` can now seal:
   *
   * - Z.ai (`zai.quota_limit`) — a 5-hour and a weekly window;
   * - MiniMax (AL29 `minimax.remains`) — a window that states its total and
   *   reset but an **unknown** used share, because the meaning of
   *   `current_interval_usage_count` is unconfirmed. The row must still
   *   render: unknown usage is a reading, not a missing row;
   * - the Kimi API Platform (`moonshot.balance`) — a `credits` window;
   * - the Kimi Code membership (AL32 `kimi_code.key_check`) — its own
   *   provider, with no usage endpoint: its source is the Messages answer's
   *   rate-limit headers, read by a quota probe, so a membership account
   *   that has not been probed yet renders with no window rather than
   *   vanishing from the table or claiming to have no source at all.
   */
  it('renders a row for every sealed coding-plan account, with its provider label (OB7)', async () => {
    const now = Date.now();
    const plan = (overrides: Partial<AccountLimits>): AccountLimits => ({
      ...account(),
      agent: 'opencode',
      plan_tier: null,
      signed_in: 'signed_in',
      availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
      windows: [],
      credentials: [],
      collectors: [],
      no_limit_source: false,
      ...overrides,
    });
    answer = () =>
      json(200, {
        now_ms: now,
        accounts: [
          plan({
            account_id: 'opencode:glm',
            name: 'glm',
            limit_provider: 'zai',
            windows: [
              window({ window_kind: 'rolling_5h', used_percent: 12, source: 'provider_api' }),
              window({ window_kind: 'weekly', used_percent: 48, source: 'provider_api' }),
            ],
            collectors: [],
          }),
          plan({
            account_id: 'opencode:mm',
            name: 'mm',
            limit_provider: 'minimax',
            windows: [
              window({
                window_kind: 'rolling_5h',
                scope: 'MiniMax-Text',
                label: 'MiniMax-Text',
                // AL29: the total and the reset are known, the share is not.
                used_percent: null,
                used: null,
                limit_value: 2000,
                unit: 'requests',
                status: 'unknown',
                source: 'provider_api',
              }),
            ],
          }),
          plan({
            account_id: 'opencode:kimi-platform',
            name: 'kimi-platform',
            limit_provider: 'moonshot',
            windows: [
              window({
                window_kind: 'credits',
                used_percent: null,
                used: null,
                limit_value: 12.5,
                unit: 'usd',
                status: 'ok',
                reset_at_ms: null,
                window_seconds: null,
                source: 'provider_api',
              }),
            ],
          }),
          plan({
            account_id: 'opencode:kimi',
            name: 'kimi',
            limit_provider: 'kimi-code',
          }),
        ],
      } satisfies AccountLimitsList);
    renderPage();
    await settle();

    // Every account has a row, and each names its own provider (AL44: by the
    // provider icon's accessible name).
    for (const [id, label] of [
      ['opencode-glm', 'Z.ai'],
      ['opencode-mm', 'MiniMax'],
      ['opencode-kimi-platform', 'Kimi API Platform'],
      ['opencode-kimi', 'Kimi Code'],
    ] as const) {
      expect(screen.getByTestId(`account-limits-row-${id}`)).not.toBeNull();
      expect(
        screen.getByTestId(`account-limits-provider-icon-${id}`).getAttribute('aria-label'),
      ).toBe(label);
    }

    // Z.ai's two windows are meters; MiniMax's row renders although its
    // share is unknown; the platform's balance is a credits reading.
    const share = (testId: string) => screen.getByTestId(testId).getAttribute('aria-valuenow');
    expect(share('account-limits-5h-opencode-glm-meter')).toBe('12');
    expect(share('account-limits-weekly-opencode-glm-meter')).toBe('48');
    expect(screen.queryByTestId('account-limits-no-windows-opencode-mm')).toBeNull();
    expect(screen.queryByTestId('account-limits-no-source-opencode-mm')).toBeNull();

    // The membership has a source (its quota probe) but no window yet, so it
    // reads as "not observed", not as "no limit source", and no provider is
    // left in the "other providers" group.
    expect(screen.getByTestId('account-limits-no-windows-opencode-kimi')).not.toBeNull();
    expect(screen.queryByTestId('account-limits-no-source-opencode-kimi')).toBeNull();
    expect(screen.queryByTestId('account-limits-guidance-opencode-kimi')).toBeNull();
    for (const id of ['opencode-glm', 'opencode-mm', 'opencode-kimi-platform', 'opencode-kimi']) {
      expect(
        screen.getByTestId(`account-limits-provider-icon-${id}`).getAttribute('aria-label'),
      ).not.toBe('Other providers');
    }
  });
});

describe('the account limits page on the hub view (AL41)', () => {
  const HUB = { origin: 'hub', hub: 'hub-a', as_of_ms: Date.now() } as const;

  it('shows the view line, the fallback banner on a view event, and the hub again', async () => {
    answer = () => json(200, { ...list(), view: HUB });
    renderPage();
    await settle();
    const stream = FakeEventSource.instances[0]!;
    stream.emit('snapshot', { ...list(), view: HUB });
    await settle();
    const region = screen.getByTestId('account-limits-view');
    expect(region.getAttribute('role')).toBe('status');
    expect(region.textContent).toBe('Fleet view from hub hub-a · live');

    // The hub is lost: the line turns into the banner before the snapshot.
    const since = Date.now() - 5 * MINUTE;
    const fallback = {
      origin: 'local_fallback',
      hub: 'hub-a',
      as_of_ms: since - MINUTE,
      hub_unreachable_since_ms: since,
      reason: 'timeout',
      scope: 'fleet',
    };
    stream.emit('view', fallback);
    await settle();
    expect(screen.getByTestId('account-limits-view')).toBe(region);
    expect(region.getAttribute('data-banner')).toBe('true');
    expect(region.textContent).toContain('Hub hub-a not answering since');
    expect(region.textContent).toContain("showing this device's local copy as of");
    stream.emit('snapshot', { ...list(), view: fallback });
    await settle();
    expect(region.getAttribute('data-banner')).toBe('true');

    // And back.
    stream.emit('view', HUB);
    stream.emit('snapshot', { ...list(), view: HUB });
    await settle();
    expect(region.getAttribute('data-banner')).toBe('false');
    expect(region.textContent).toBe('Fleet view from hub hub-a · live');
  });

  it('re-reads the account device_status_updated names, and applies its refresh mark', async () => {
    answer = () => json(200, { ...list(), view: HUB });
    accountAnswer = () =>
      json(200, {
        ...account(),
        refreshing: {
          started_at_ms: Date.now() - 20_000,
          trigger: 'stale',
          device_id: 'device-al41-other',
        },
      } satisfies AccountLimits);
    renderPage();
    await settle();
    const stream = FakeEventSource.instances[0]!;
    stream.emit('snapshot', { ...list(), view: HUB });
    await settle();
    const callsBefore = listCalls;
    stream.emit('device_status_updated', {
      device_id: 'device-al41-other',
      accounts: ['claude:work-a'],
      now_ms: Date.now(),
    });
    await settle();
    expect(accountReads).toEqual(['/api/v1/account-limits/claude%3Awork-a']);
    // Applied in place: no list read.
    expect(listCalls).toBe(callsBefore);
    expect(
      screen.getByTestId('account-limits-liveness-claude-work-a').getAttribute('data-refreshing'),
    ).toBe('true');
    expect(screen.getByTestId('account-limits-refreshing-claude-work-a').textContent).toContain(
      'Refreshing… on device-al41-other',
    );

    // An account the page does not hold: the list is re-read instead.
    stream.emit('device_status_updated', {
      device_id: 'device-al41-other',
      accounts: ['claude:work-new'],
      now_ms: Date.now(),
    });
    await settle();
    expect(listCalls).toBe(callsBefore + 1);
  });

  it("waits for refresh_pushed before saying the hub has a refresh's reading", async () => {
    answer = () => json(200, { ...list(), view: HUB });
    renderPage();
    await settle();
    const stream = FakeEventSource.instances[0]!;
    stream.emit('snapshot', { ...list(), view: HUB });
    await settle();
    screen.getByTestId('account-limits-toggle-claude-work-a').click();
    const button = screen.getByRole('button', { name: 'Refresh limits of work-a (claude)' });
    const line = screen.getByTestId('account-limits-refresh-status-claude-work-a');
    refreshAnswer = () => json(202, { refresh_id: 'r-41', accounts: ['claude:work-a'] });
    button.click();
    await settle();
    stream.emit('refresh_started', {
      refresh_id: 'r-41',
      account_id: 'claude:work-a',
      now_ms: Date.now(),
    });
    stream.emit('refresh_finished', {
      refresh_id: 'r-41',
      account_id: 'claude:work-a',
      outcome: 'ok',
      collector: 'anthropic.oauth_usage',
      windows: 2,
      now_ms: Date.now(),
    });
    await settle();
    expect(line.textContent).toBe(
      'Refreshed from the provider API (2 windows) on this device; sending it to the hub…',
    );
    stream.emit('refresh_pushed', {
      refresh_id: 'r-41',
      account_id: 'claude:work-a',
      acked: true,
      now_ms: Date.now(),
    });
    await settle();
    expect(line.textContent).toBe('Refreshed from the provider API (2 windows); the hub has it');
  });

  it('coalesces a burst of device_status_updated into one re-read at a time', async () => {
    answer = () => json(200, { ...list(), view: HUB });
    // Each re-read hangs until the test answers it, as a slow hub would.
    const pending: Array<() => void> = [];
    accountAnswer = () =>
      new Promise<Response>(resolve => {
        pending.push(() => resolve(json(200, account())));
      });
    renderPage();
    await settle();
    const stream = FakeEventSource.instances[0]!;
    stream.emit('snapshot', { ...list(), view: HUB });
    await settle();
    const callsBefore = listCalls;
    const burst = () =>
      stream.emit('device_status_updated', {
        device_id: 'device-al41-other',
        accounts: ['claude:work-a'],
        now_ms: Date.now(),
      });
    burst();
    await settle();
    expect(accountReads).toHaveLength(1);
    // Ten more while the first is in flight: none starts a request now.
    for (let i = 0; i < 10; i += 1) burst();
    await settle();
    expect(accountReads).toHaveLength(1);
    // The first answers: the ten are re-read once, together.
    pending.shift()!();
    await settle();
    expect(accountReads).toHaveLength(2);
    pending.shift()!();
    await settle();
    expect(accountReads).toHaveLength(2);
    expect(pending).toHaveLength(0);
    expect(listCalls).toBe(callsBefore);
  });

  it('does not wait for refresh_pushed on a page the hub serves itself', async () => {
    // A hub marks its own answers `{origin: hub}` without a catalog name; it
    // pushes to no hub, so no `refresh_pushed` ever comes.
    const OWN_HUB = { origin: 'hub', as_of_ms: Date.now() } as const;
    answer = () => json(200, { ...list(), view: OWN_HUB });
    renderPage();
    await settle();
    const stream = FakeEventSource.instances[0]!;
    stream.emit('snapshot', { ...list(), view: OWN_HUB });
    await settle();
    expect(screen.getByTestId('account-limits-view').textContent).toBe(
      'Fleet view from this hub · live',
    );
    screen.getByTestId('account-limits-toggle-claude-work-a').click();
    const button = screen.getByRole('button', { name: 'Refresh limits of work-a (claude)' });
    const line = screen.getByTestId('account-limits-refresh-status-claude-work-a');
    refreshAnswer = () => json(202, { refresh_id: 'r-41h', accounts: ['claude:work-a'] });
    button.click();
    await settle();
    stream.emit('refresh_started', {
      refresh_id: 'r-41h',
      account_id: 'claude:work-a',
      now_ms: Date.now(),
    });
    stream.emit('refresh_finished', {
      refresh_id: 'r-41h',
      account_id: 'claude:work-a',
      outcome: 'ok',
      collector: 'anthropic.oauth_usage',
      windows: 2,
      now_ms: Date.now(),
    });
    await settle();
    expect(line.textContent).toBe('Refreshed from the provider API (2 windows)');
  });
});
