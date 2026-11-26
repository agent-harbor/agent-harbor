/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the account limits notifications (`account-limits-notifications.ts`,
 * Account-Limits-Dashboard AL21): the decision (off by default, pinned
 * accounts only, becoming available again, crossing 90 %, debounce, no
 * secrets) and the stream reader.
 *
 * Mock justification: the stream reader's `fetch` is replaced by a fake that
 * returns a scripted `text/event-stream` body and records the request, so the
 * test checks the exact URL and `Authorization` header without a daemon; the
 * timers are replaced so reconnects are observed, not waited for. The real
 * stream is the daemon's (`crates/ah-rest-server` account limits SSE tests),
 * and the menu path through a real Electron app is
 * `tests/account-limits.spec.ts`. Every account, device and token here is an
 * invented fixture.
 */

import * as http from 'node:http';
import type { AddressInfo } from 'node:net';

import { test, expect } from '@playwright/test';
import type {
  AccountAvailability,
  AccountLimitWindow,
  AccountLimits,
  AccountLimitsEvent,
  AccountLimitsView,
} from '@agent-harbor/rest-client';

import {
  AccountLimitsEventFeed,
  AccountLimitsNotifier,
  CROSSING_PERCENT,
  NOTIFICATION_DEBOUNCE_MS,
  ServerSentEventParser,
  accountLimitsEventsUrl,
  availabilityClass,
  toAccountLimitsEvent,
  type AccountLimitsNotificationSettings,
} from '../account-limits-notifications';
import { DEFAULT_GUI_CONFIG } from '../config';

const PINNED = 'claude:al21-work';
const OTHER = 'codex:al21-side';
const DEVICE = 'al21-device-invented';

const ON: AccountLimitsNotificationSettings = { enabled: true, pinnedAccounts: [PINNED] };

const AVAILABLE: AccountAvailability = {
  state: 'now',
  available_at_ms: null,
  reason: null,
  stale: false,
};
const LIMITED: AccountAvailability = {
  state: 'at',
  available_at_ms: 2_000_000,
  reason: null,
  stale: false,
};
const STALE: AccountAvailability = {
  state: 'unknown',
  available_at_ms: null,
  reason: 'stale',
  stale: true,
};

function window(
  kind: string,
  usedPercent: number | null,
  extra: Partial<AccountLimitWindow> = {},
): AccountLimitWindow {
  return {
    window_kind: kind,
    scope: '',
    label: null,
    used_percent: usedPercent,
    used: null,
    limit_value: null,
    unit: null,
    status: usedPercent !== null && usedPercent >= 100 ? 'limited' : 'ok',
    reset_at_ms: 3_000_000,
    window_seconds: 5 * 3600,
    observed_at_ms: 1_000_000,
    freshness: 'fresh',
    source: 'provider_api',
    source_detail: null,
    device_id: DEVICE,
    ...extra,
  };
}

function account(
  accountId: string,
  availability: AccountAvailability,
  windows: AccountLimitWindow[],
): AccountLimits {
  const [agent, name] = accountId.split(':') as [string, string];
  return {
    account_id: accountId,
    agent,
    name,
    limit_provider: agent === 'claude' ? 'anthropic' : 'openai-chatgpt',
    plan_tier: null,
    signed_in: 'signed_in',
    availability,
    windows,
    credentials: [],
    collectors: [],
    no_limit_source: false,
  };
}

function snapshot(...accounts: AccountLimits[]): AccountLimitsEvent {
  return { type: 'snapshot', data: { now_ms: 1_000_000, accounts } };
}

function windowUpdated(
  accountId: string,
  availability: AccountAvailability,
  w: AccountLimitWindow,
): AccountLimitsEvent {
  return {
    type: 'window_updated',
    data: { account_id: accountId, availability, window: w, now_ms: 1_000_000 },
  };
}

function credentialsUpdated(
  accountId: string,
  availability: AccountAvailability,
): AccountLimitsEvent {
  return {
    type: 'credentials_updated',
    data: {
      account_id: accountId,
      signed_in: 'signed_in',
      plan_tier: null,
      availability,
      credentials: [],
      now_ms: 1_000_000,
    },
  };
}

/** A notifier on a controllable clock; `debounceMs: 0` isolates the other rules. */
function notifier(debounceMs?: number): {
  n: AccountLimitsNotifier;
  advance: (ms: number) => void;
} {
  let now = 10_000_000;
  return {
    n: new AccountLimitsNotifier({
      now: () => now,
      ...(debounceMs === undefined ? {} : { debounceMs }),
    }),
    advance: ms => {
      now += ms;
    },
  };
}

test.describe('account limits notifications: settings', () => {
  test('are off by default and pin nothing', () => {
    expect(DEFAULT_GUI_CONFIG).toMatchObject({
      accountLimitsNotifications: false,
      pinnedAccounts: [],
    });
  });

  test('off: a pinned account that becomes available is not notified', () => {
    const { n } = notifier();
    const off = { enabled: false, pinnedAccounts: [PINNED] };
    n.handle(snapshot(account(PINNED, LIMITED, [])), off);
    expect(n.handle(credentialsUpdated(PINNED, AVAILABLE), off)).toEqual([]);
  });

  test('only pinned accounts are notified', () => {
    const { n } = notifier();
    n.handle(snapshot(account(PINNED, LIMITED, []), account(OTHER, LIMITED, [])), ON);
    expect(n.handle(credentialsUpdated(OTHER, AVAILABLE), ON)).toEqual([]);
    const pinned = n.handle(credentialsUpdated(PINNED, AVAILABLE), ON);
    expect(pinned.map(item => item.accountId)).toEqual([PINNED]);
  });

  test('turning notifications on later does not replay an earlier change', () => {
    const { n } = notifier();
    const off = { enabled: false, pinnedAccounts: [PINNED] };
    n.handle(snapshot(account(PINNED, LIMITED, [window('weekly', 50)])), off);
    n.handle(credentialsUpdated(PINNED, AVAILABLE), off);
    n.handle(windowUpdated(PINNED, AVAILABLE, window('weekly', 95)), off);
    // Now on: the state already reads available and 95 %, so nothing fires.
    expect(n.handle(windowUpdated(PINNED, AVAILABLE, window('weekly', 96)), ON)).toEqual([]);
    expect(n.handle(credentialsUpdated(PINNED, AVAILABLE), ON)).toEqual([]);
  });
});

test.describe('account limits notifications: reset', () => {
  test('after a reset (the stream stopped) the next reading is a baseline', () => {
    const { n } = notifier();
    n.handle(snapshot(account(PINNED, LIMITED, [window('weekly', 50)])), ON);
    n.reset();
    // Meanwhile the account became available and crossed 90 %: not reported.
    expect(n.handle(snapshot(account(PINNED, AVAILABLE, [window('weekly', 95)])), ON)).toEqual([]);
  });
});

test.describe('account limits notifications: becoming available', () => {
  test('a limited account that becomes available is notified once', () => {
    const { n } = notifier();
    expect(n.handle(snapshot(account(PINNED, LIMITED, [])), ON)).toEqual([]);
    const result = n.handle(credentialsUpdated(PINNED, AVAILABLE), ON);
    expect(result).toEqual([
      {
        accountId: PINNED,
        kind: 'available',
        title: 'Account available: al21-work',
        body: 'al21-work can be used again.',
      },
    ]);
    expect(n.handle(credentialsUpdated(PINNED, AVAILABLE), ON)).toEqual([]);
  });

  test('a window update that carries the new availability notifies too', () => {
    const { n } = notifier();
    n.handle(snapshot(account(PINNED, LIMITED, [window('rolling_5h', 100)])), ON);
    const result = n.handle(windowUpdated(PINNED, AVAILABLE, window('rolling_5h', 0)), ON);
    expect(result.map(item => item.kind)).toEqual(['available']);
  });

  test('the first reading is a baseline, not a transition', () => {
    const { n } = notifier();
    expect(n.handle(snapshot(account(PINNED, AVAILABLE, [])), ON)).toEqual([]);
  });

  test('a stale reading in between keeps the account limited', () => {
    const { n } = notifier();
    n.handle(snapshot(account(PINNED, LIMITED, [])), ON);
    expect(n.handle(credentialsUpdated(PINNED, STALE), ON)).toEqual([]);
    expect(n.handle(credentialsUpdated(PINNED, AVAILABLE), ON).map(item => item.kind)).toEqual([
      'available',
    ]);
  });

  test('unknown (signed out, stale) never counts as available or limited', () => {
    expect(availabilityClass(STALE)).toBe('unknown');
    expect(availabilityClass({ ...STALE, reason: 'signed_out', stale: false })).toBe('unknown');
    expect(availabilityClass({ ...STALE, reason: 'limited_reset_unknown', stale: false })).toBe(
      'limited',
    );
    const { n } = notifier();
    n.handle(snapshot(account(PINNED, STALE, [])), ON);
    expect(n.handle(credentialsUpdated(PINNED, AVAILABLE), ON)).toEqual([]);
  });
});

test.describe('account limits notifications: crossing 90 %', () => {
  test('a window that crosses 90 % is notified with its kind', () => {
    const { n } = notifier();
    n.handle(snapshot(account(PINNED, AVAILABLE, [window('weekly', 85)])), ON);
    const result = n.handle(windowUpdated(PINNED, AVAILABLE, window('weekly', 91)), ON);
    expect(result).toEqual([
      {
        accountId: PINNED,
        kind: 'crossed',
        windowKey: 'weekly:',
        title: 'Account near its limit: al21-work',
        body: 'Weekly window of al21-work is above 90 %.',
      },
    ]);
  });

  test('exactly 90 % crosses; 89.9 % does not', () => {
    expect(CROSSING_PERCENT).toBe(90);
    const { n } = notifier();
    n.handle(snapshot(account(PINNED, AVAILABLE, [window('rolling_5h', 80)])), ON);
    expect(n.handle(windowUpdated(PINNED, AVAILABLE, window('rolling_5h', 89.9)), ON)).toEqual([]);
    expect(
      n.handle(windowUpdated(PINNED, AVAILABLE, window('rolling_5h', 90)), ON).map(i => i.kind),
    ).toEqual(['crossed']);
  });

  test('staying above 90 % is not a new crossing', () => {
    const { n } = notifier(0);
    n.handle(snapshot(account(PINNED, AVAILABLE, [window('weekly', 80)])), ON);
    expect(n.handle(windowUpdated(PINNED, AVAILABLE, window('weekly', 92)), ON)).toHaveLength(1);
    expect(n.handle(windowUpdated(PINNED, AVAILABLE, window('weekly', 97)), ON)).toEqual([]);
  });

  test('a window first seen above 90 % is a baseline', () => {
    const { n } = notifier();
    expect(n.handle(snapshot(account(PINNED, AVAILABLE, [window('weekly', 95)])), ON)).toEqual([]);
    expect(n.handle(windowUpdated(PINNED, AVAILABLE, window('rolling_5h', 96)), ON)).toEqual([]);
  });

  test('credits balances and windows without a percentage never cross', () => {
    const { n } = notifier();
    n.handle(
      snapshot(account(PINNED, AVAILABLE, [window('credits', 10), window('daily', null)])),
      ON,
    );
    expect(n.handle(windowUpdated(PINNED, AVAILABLE, window('credits', 99)), ON)).toEqual([]);
    expect(n.handle(windowUpdated(PINNED, AVAILABLE, window('daily', null)), ON)).toEqual([]);
  });

  test('windows are told apart by kind and scope; the text names the kind only', () => {
    const { n } = notifier();
    const scoped = (p: number) => window('weekly', p, { scope: 'opus' });
    n.handle(snapshot(account(PINNED, AVAILABLE, [window('weekly', 50), scoped(80)])), ON);
    const result = n.handle(windowUpdated(PINNED, AVAILABLE, scoped(95)), ON);
    expect(result.map(item => item.windowKey)).toEqual(['weekly:opus']);
    expect(result[0]?.body).toBe('Weekly window of al21-work is above 90 %.');
  });
});

test.describe('account limits notifications: debounce', () => {
  test('a flapping account is notified once per debounce interval', () => {
    const { n, advance } = notifier();
    n.handle(snapshot(account(PINNED, LIMITED, [])), ON);
    expect(n.handle(credentialsUpdated(PINNED, AVAILABLE), ON)).toHaveLength(1);
    for (let flap = 0; flap < 5; flap += 1) {
      advance(60_000);
      n.handle(credentialsUpdated(PINNED, LIMITED), ON);
      expect(n.handle(credentialsUpdated(PINNED, AVAILABLE), ON)).toEqual([]);
    }
    advance(NOTIFICATION_DEBOUNCE_MS);
    n.handle(credentialsUpdated(PINNED, LIMITED), ON);
    expect(n.handle(credentialsUpdated(PINNED, AVAILABLE), ON)).toHaveLength(1);
  });

  test('a percentage flapping across 90 % is notified once per interval', () => {
    const { n, advance } = notifier();
    n.handle(snapshot(account(PINNED, AVAILABLE, [window('weekly', 89)])), ON);
    expect(n.handle(windowUpdated(PINNED, AVAILABLE, window('weekly', 90)), ON)).toHaveLength(1);
    advance(60_000);
    n.handle(windowUpdated(PINNED, AVAILABLE, window('weekly', 89)), ON);
    expect(n.handle(windowUpdated(PINNED, AVAILABLE, window('weekly', 90)), ON)).toEqual([]);
    advance(NOTIFICATION_DEBOUNCE_MS);
    n.handle(
      windowUpdated(PINNED, AVAILABLE, window('weekly', 0, { freshness: 'rolled_over' })),
      ON,
    );
    expect(n.handle(windowUpdated(PINNED, AVAILABLE, window('weekly', 93)), ON)).toHaveLength(1);
  });

  test('the debounce of one kind or window does not hold back another', () => {
    const { n } = notifier();
    n.handle(
      snapshot(account(PINNED, LIMITED, [window('weekly', 80), window('rolling_5h', 80)])),
      ON,
    );
    expect(n.handle(windowUpdated(PINNED, LIMITED, window('weekly', 95)), ON)).toHaveLength(1);
    expect(n.handle(windowUpdated(PINNED, LIMITED, window('rolling_5h', 95)), ON)).toHaveLength(1);
    expect(n.handle(credentialsUpdated(PINNED, AVAILABLE), ON)).toHaveLength(1);
  });
});

test.describe('account limits notifications: privacy', () => {
  test('a notification carries the display name and the window kind only', () => {
    const { n } = notifier();
    const w = (p: number) =>
      window('weekly', p, { scope: 'invented-scope', source_detail: 'invented-detail' });
    n.handle(snapshot(account(PINNED, LIMITED, [w(80)])), ON);
    const shown = [
      ...n.handle(windowUpdated(PINNED, LIMITED, w(97.25)), ON),
      ...n.handle(credentialsUpdated(PINNED, AVAILABLE), ON),
    ];
    expect(shown).toHaveLength(2);
    for (const item of shown) {
      const text = `${item.title}\n${item.body}`;
      for (const forbidden of [DEVICE, 'invented-scope', 'invented-detail', '97', 'claude:']) {
        expect(text, forbidden).not.toContain(forbidden);
      }
      expect(text).toContain('al21-work');
    }
  });
});

test.describe('account limits stream', () => {
  test('the SSE parser handles split chunks, CRLF, comments and multi-line data', () => {
    const parser = new ServerSentEventParser();
    expect(parser.push(': keep-alive\r\n\r\nevent: snap')).toEqual([]);
    expect(parser.push('shot\r\ndata: {"a":\r\ndata: 1}\r')).toEqual([]);
    expect(parser.push('\n\r\n')).toEqual([{ event: 'snapshot', data: '{"a":\n1}' }]);
    expect(parser.push('data:x\n\nevent: only-type\n\n')).toEqual([
      { event: 'message', data: 'x' },
    ]);
  });

  test('only account limits events with JSON data are passed on', () => {
    expect(toAccountLimitsEvent({ event: 'window_updated', data: '{"account_id":"x"}' })).toEqual({
      type: 'window_updated',
      data: { account_id: 'x' },
    });
    expect(toAccountLimitsEvent({ event: 'message', data: '{}' })).toBeNull();
    expect(toAccountLimitsEvent({ event: 'snapshot', data: 'not json' })).toBeNull();
  });

  test('the feed sends the GUI token, delivers events and reconnects', async () => {
    const credential = { url: 'http://127.0.0.1:4411/', token: 'invented-feed-token' };
    expect(accountLimitsEventsUrl(credential)).toBe(
      'http://127.0.0.1:4411/api/v1/account-limits/events',
    );
    const requests: { url: string; headers: Record<string, string> }[] = [];
    const encoder = new TextEncoder();
    const fetchImpl = (async (url: string, init: { headers: Record<string, string> }) => {
      requests.push({ url, headers: init.headers });
      const body = new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(encoder.encode('event: snapshot\ndata: {"now_ms":1,"accounts":[]}\n'));
          controller.enqueue(encoder.encode('\n'));
          controller.close();
        },
      });
      return new Response(body, { status: 200 });
    }) as unknown as typeof fetch;
    const retries: number[] = [];
    let retry: (() => void) | null = null;
    const events: AccountLimitsEvent[] = [];
    const feed = new AccountLimitsEventFeed(event => events.push(event), {
      fetchImpl,
      setTimeoutImpl: ((fn: () => void, ms: number) => {
        retries.push(ms);
        retry = fn;
        return 1;
      }) as unknown as typeof setTimeout,
      clearTimeoutImpl: (() => undefined) as unknown as typeof clearTimeout,
      logger: { warn: () => undefined },
    });
    feed.start(credential);
    await expect.poll(() => retries.length).toBe(1);
    expect(requests[0]).toEqual({
      url: 'http://127.0.0.1:4411/api/v1/account-limits/events',
      headers: { accept: 'text/event-stream', authorization: 'AhUiToken invented-feed-token' },
    });
    expect(events).toEqual([{ type: 'snapshot', data: { now_ms: 1, accounts: [] } }]);
    // The stream ended after an event: reopened after the first delay.
    expect(retries).toEqual([5_000]);
    (retry as unknown as () => void)();
    await expect.poll(() => requests.length).toBe(2);
    feed.stop();
    expect(feed.isRunning()).toBe(false);
  });

  test('a refused stream backs off, doubling to the cap', async () => {
    const fetchImpl = (async () => new Response('', { status: 401 })) as unknown as typeof fetch;
    const retries: number[] = [];
    let retry: (() => void) | null = null;
    const warnings: string[] = [];
    const feed = new AccountLimitsEventFeed(() => undefined, {
      fetchImpl,
      retryMs: 1_000,
      maxRetryMs: 3_000,
      setTimeoutImpl: ((fn: () => void, ms: number) => {
        retries.push(ms);
        retry = fn;
        return 1;
      }) as unknown as typeof setTimeout,
      clearTimeoutImpl: (() => undefined) as unknown as typeof clearTimeout,
      logger: { warn: (...args: unknown[]) => warnings.push(args.join(' ')) },
    });
    feed.start({ url: 'http://127.0.0.1:4411/', token: 'invented-refused-token' });
    for (let attempt = 1; attempt <= 3; attempt += 1) {
      await expect.poll(() => retries.length).toBe(attempt);
      (retry as unknown as () => void)();
    }
    await expect.poll(() => retries.length).toBe(4);
    expect(retries).toEqual([1_000, 2_000, 3_000, 3_000]);
    expect(warnings.join('\n')).toContain('401');
    expect(warnings.join('\n')).not.toContain('invented-refused-token');
    feed.stop();
  });
});

test.describe('account limits stream: bounded memory', () => {
  test('an unterminated line longer than the cap is refused', () => {
    const parser = new ServerSentEventParser(64);
    expect(parser.push('data: ' + 'x'.repeat(40))).toEqual([]);
    expect(() => parser.push('y'.repeat(40))).toThrow(/exceeds 64 characters/);
  });

  test('an event whose data lines add up past the cap is refused', () => {
    const parser = new ServerSentEventParser(64);
    expect(parser.push('data: ' + 'a'.repeat(30) + '\n')).toEqual([]);
    expect(() => parser.push('data: ' + 'b'.repeat(40) + '\n')).toThrow(/exceeds 64 characters/);
  });

  test('events below the cap, one after another, never accumulate', () => {
    const parser = new ServerSentEventParser(64);
    for (let index = 0; index < 100; index += 1) {
      expect(parser.push(`event: snapshot\ndata: ${'z'.repeat(40)}\n\n`)).toHaveLength(1);
    }
  });

  test('the feed drops a runaway stream, releases its body and reopens it later', async () => {
    let cancelled = false;
    let fetches = 0;
    const fetchImpl = (async (_url: string, init: { signal: AbortSignal }) => {
      fetches += 1;
      const encoder = new TextEncoder();
      const body = new ReadableStream<Uint8Array>({
        // A line that never ends: one 1 Ki chunk per read, forever.
        pull(controller) {
          controller.enqueue(encoder.encode('data: ' + 'r'.repeat(1024)));
        },
        cancel() {
          cancelled = true;
        },
      });
      init.signal.addEventListener('abort', () => {
        cancelled = true;
      });
      return new Response(body, { status: 200 });
    }) as unknown as typeof fetch;
    const retries: number[] = [];
    const warnings: string[] = [];
    const events: AccountLimitsEvent[] = [];
    const feed = new AccountLimitsEventFeed(event => events.push(event), {
      fetchImpl,
      maxEventChars: 16 * 1024,
      setTimeoutImpl: ((_fn: () => void, ms: number) => {
        retries.push(ms);
        return 1;
      }) as unknown as typeof setTimeout,
      clearTimeoutImpl: (() => undefined) as unknown as typeof clearTimeout,
      logger: { warn: (...args: unknown[]) => warnings.push(args.join(' ')) },
    });
    feed.start({ url: 'http://127.0.0.1:4411/', token: 'invented-runaway-token' });
    await expect.poll(() => retries.length, { timeout: 5_000 }).toBe(1);
    expect(fetches).toBe(1);
    expect(events).toEqual([]);
    expect(cancelled).toBe(true);
    expect(warnings.join('\n')).toContain('exceeds');
    expect(warnings.join('\n')).not.toContain('invented-runaway-token');
    feed.stop();
  });
});

test.describe('account limits stream: redirects', () => {
  test('the feed never follows a redirect, so the token goes to the daemon only', async () => {
    // Two real loopback servers: the "daemon" redirects the stream to the
    // other, which stands for any origin the token must not reach.
    const elsewhere: { authorization: string | null }[] = [];
    const other = http.createServer((req, res) => {
      elsewhere.push({ authorization: req.headers.authorization ?? null });
      res.writeHead(200, { 'Content-Type': 'text/event-stream' });
      res.end('event: snapshot\ndata: {"now_ms":1,"accounts":[]}\n\n');
    });
    await new Promise<void>(resolve => other.listen(0, '127.0.0.1', resolve));
    const otherPort = (other.address() as AddressInfo).port;
    const daemon = http.createServer((_req, res) => {
      res.writeHead(307, { Location: `http://127.0.0.1:${otherPort}/collect` });
      res.end();
    });
    await new Promise<void>(resolve => daemon.listen(0, '127.0.0.1', resolve));
    const daemonPort = (daemon.address() as AddressInfo).port;

    const retries: number[] = [];
    const events: AccountLimitsEvent[] = [];
    const feed = new AccountLimitsEventFeed(event => events.push(event), {
      setTimeoutImpl: ((_fn: () => void, ms: number) => {
        retries.push(ms);
        return 1;
      }) as unknown as typeof setTimeout,
      clearTimeoutImpl: (() => undefined) as unknown as typeof clearTimeout,
      logger: { warn: () => undefined },
    });
    try {
      feed.start({ url: `http://127.0.0.1:${daemonPort}/`, token: 'invented-redirect-token' });
      await expect.poll(() => retries.length, { timeout: 10_000 }).toBe(1);
      expect(elsewhere).toEqual([]);
      expect(events).toEqual([]);
    } finally {
      feed.stop();
      await new Promise(resolve => daemon.close(resolve));
      await new Promise(resolve => other.close(resolve));
    }
  });
});

test.describe('account limits stream: stopping', () => {
  test('stop closes an open stream and schedules no reconnect', async () => {
    let aborted = false;
    let fetches = 0;
    const fetchImpl = (async (_url: string, init: { signal: AbortSignal }) => {
      fetches += 1;
      // A stream that stays open, as the daemon's does between events.
      const body = new ReadableStream<Uint8Array>({
        start(controller) {
          init.signal.addEventListener('abort', () => {
            aborted = true;
            controller.error(new DOMException('aborted', 'AbortError'));
          });
        },
      });
      return new Response(body, { status: 200 });
    }) as unknown as typeof fetch;
    const retries: number[] = [];
    const warnings: string[] = [];
    const feed = new AccountLimitsEventFeed(() => undefined, {
      fetchImpl,
      setTimeoutImpl: ((_fn: () => void, ms: number) => {
        retries.push(ms);
        return 1;
      }) as unknown as typeof setTimeout,
      clearTimeoutImpl: (() => undefined) as unknown as typeof clearTimeout,
      logger: { warn: (...args: unknown[]) => warnings.push(args.join(' ')) },
    });
    feed.start({ url: 'http://127.0.0.1:4411/', token: 'invented-open-token' });
    await expect.poll(() => fetches).toBe(1);
    feed.stop();
    expect(feed.isRunning()).toBe(false);
    expect(aborted).toBe(true);
    // Let the aborted read settle: it neither reconnects nor warns.
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(retries).toEqual([]);
    expect(warnings).toEqual([]);
    expect(fetches).toBe(1);
  });

  test('stop cancels a pending reconnect', async () => {
    let fetches = 0;
    const fetchImpl = (async () => {
      fetches += 1;
      return new Response('', { status: 503 });
    }) as unknown as typeof fetch;
    const TIMER = 42;
    const cleared: unknown[] = [];
    let pending: (() => void) | null = null;
    const feed = new AccountLimitsEventFeed(() => undefined, {
      fetchImpl,
      setTimeoutImpl: ((fn: () => void) => {
        pending = fn;
        return TIMER;
      }) as unknown as typeof setTimeout,
      clearTimeoutImpl: ((handle: unknown) => {
        cleared.push(handle);
      }) as unknown as typeof clearTimeout,
      logger: { warn: () => undefined },
    });
    feed.start({ url: 'http://127.0.0.1:4411/', token: 'invented-pending-token' });
    await expect.poll(() => pending !== null).toBe(true);
    feed.stop();
    expect(cleared).toEqual([TIMER]);
    // Even a timer that fired anyway does not reopen the stream.
    (pending as unknown as () => void)();
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(fetches).toBe(1);
  });
});

// AL41: the stream relays the hub's fleet view; a switch between it and the
// daemon's local copy is followed by a snapshot of the other origin.
test.describe('account limits notifications: the hub view (AL41)', () => {
  const HUB: AccountLimitsView = { origin: 'hub', hub: 'al41-hub', as_of_ms: 1_000_000 };
  const FALLBACK: AccountLimitsView = {
    origin: 'local_fallback',
    hub: 'al41-hub',
    as_of_ms: 900_000,
    hub_unreachable_since_ms: 950_000,
    reason: 'unreachable',
    scope: 'fleet',
  };
  const viewed = (view: AccountLimitsView, ...accounts: AccountLimits[]): AccountLimitsEvent => ({
    type: 'snapshot',
    data: { now_ms: 1_000_000, accounts, view },
  });
  const viewEvent = (view: AccountLimitsView): AccountLimitsEvent => ({ type: 'view', data: view });

  test('the snapshot after a view change is a baseline, both ways', () => {
    const { n } = notifier();
    n.handle(viewed(HUB, account(PINNED, LIMITED, [window('weekly', 50)])), ON);
    // The hub is lost: the local copy says available and 95 %, the hub said
    // limited and 50 %. Not a change of the account.
    expect(n.handle(viewEvent(FALLBACK), ON)).toEqual([]);
    expect(
      n.handle(viewed(FALLBACK, account(PINNED, AVAILABLE, [window('weekly', 95)])), ON),
    ).toEqual([]);
    // And back to the hub, which still says limited and 50 %.
    expect(n.handle(viewEvent(HUB), ON)).toEqual([]);
    expect(n.handle(viewed(HUB, account(PINNED, LIMITED, [window('weekly', 50)])), ON)).toEqual([]);
    // The positive control: a change within one origin still notifies.
    expect(
      n.handle(windowUpdated(PINNED, AVAILABLE, window('weekly', 92)), ON).map(item => item.kind),
    ).toEqual(['available', 'crossed']);
  });

  test("a snapshot of another origin is a baseline without a view event, and the same origin's is not", () => {
    const { n } = notifier();
    n.handle(viewed(HUB, account(PINNED, LIMITED, [])), ON);
    expect(n.handle(viewed(FALLBACK, account(PINNED, AVAILABLE, [])), ON)).toEqual([]);
    // Same origin (the fallback stream re-sends a snapshot after local writes).
    n.handle(viewed(FALLBACK, account(PINNED, LIMITED, [])), ON);
    expect(
      n.handle(viewed(FALLBACK, account(PINNED, AVAILABLE, [])), ON).map(item => item.kind),
    ).toEqual(['available']);
  });

  test("another device's reading through the relayed stream notifies once", () => {
    const { n } = notifier();
    n.handle(viewed(HUB, account(PINNED, AVAILABLE, [window('rolling_5h', 60)])), ON);
    const otherDevice = (percent: number) =>
      windowUpdated(
        PINNED,
        AVAILABLE,
        window('rolling_5h', percent, { device_id: 'al41-executor-invented' }),
      );
    const first = n.handle(otherDevice(91), ON);
    expect(first.map(item => item.kind)).toEqual(['crossed']);
    expect(JSON.stringify(first)).not.toContain('al41-executor-invented');
    expect(n.handle(otherDevice(95), ON)).toEqual([]);
  });

  test("a reconnected stream's first snapshot is a baseline", () => {
    const { n } = notifier();
    n.handle(viewed(HUB, account(PINNED, LIMITED, [window('weekly', 50)])), ON);
    n.rebaseline();
    expect(n.handle(viewed(HUB, account(PINNED, AVAILABLE, [window('weekly', 95)])), ON)).toEqual(
      [],
    );
    // Only the first: the next change is a transition again.
    n.handle(windowUpdated(PINNED, LIMITED, window('weekly', 100)), ON);
    expect(n.handle(credentialsUpdated(PINNED, AVAILABLE), ON).map(item => item.kind)).toEqual([
      'available',
    ]);
  });

  test('the feed passes view events on, and tells the notifier when a stream opens', async () => {
    expect(toAccountLimitsEvent({ event: 'view', data: '{"origin":"hub","as_of_ms":1}' })).toEqual({
      type: 'view',
      data: { origin: 'hub', as_of_ms: 1 },
    });
    const encoder = new TextEncoder();
    const order: string[] = [];
    const fetchImpl = (async () => {
      const body = new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(
            encoder.encode('event: snapshot\ndata: {"now_ms":1,"accounts":[]}\n\n'),
          );
          controller.close();
        },
      });
      return new Response(body, { status: 200 });
    }) as unknown as typeof fetch;
    const refused = (async () => new Response('', { status: 503 })) as unknown as typeof fetch;
    let retries = 0;
    const options = {
      setTimeoutImpl: (() => {
        retries += 1;
        return 1;
      }) as unknown as typeof setTimeout,
      clearTimeoutImpl: (() => undefined) as unknown as typeof clearTimeout,
      logger: { warn: () => undefined },
      onOpen: () => order.push('open'),
    };
    const feed = new AccountLimitsEventFeed(event => order.push(event.type), {
      ...options,
      fetchImpl,
    });
    feed.start({ url: 'http://127.0.0.1:4411/', token: 'invented-open-token' });
    await expect.poll(() => retries).toBe(1);
    expect(order).toEqual(['open', 'snapshot']);
    feed.stop();
    // A refused stream never opened.
    const closed = new AccountLimitsEventFeed(event => order.push(event.type), {
      ...options,
      fetchImpl: refused,
    });
    order.length = 0;
    closed.start({ url: 'http://127.0.0.1:4411/', token: 'invented-open-token' });
    await expect.poll(() => retries).toBe(2);
    expect(order).toEqual([]);
    closed.stop();
  });
});
