/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for starting the client attention reporter at app start
 * (specs/UI-Introspection-and-Steering-Broker.md § Client Attention Reports).
 *
 * The real reporter runs, in jsdom with fake timers. Two things are
 * substituted:
 * - `fetch`, by a recorder of the requests the reporter makes, because this
 *   tests what is sent and when; the server half (that a report makes a device
 *   "at the screen") is crates/ah-rest-server/tests/notification_whereabouts.rs
 *   against the real server;
 * - the session check, by a fixed answer, because what it asks of the hub is
 *   webui-session.ts's own test.
 *
 * The reporter's own timing (the 20 s re-report, the report on a visibility or
 * focus change, the 5 s input throttle) is attention-reporter.test.ts's.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ATTENTION_REPORT_INTERVAL_MS, startAttentionReporter } from './attention-reporter';
import {
  type AppAttentionEnvironment,
  attentionRoute,
  resetAppAttentionReporterForTests,
  startAppAttentionReporter,
} from './attention-startup';
import type { WebSessionStatus } from './webui-session';

interface Recorded {
  url: string;
  method: string;
  body: string | undefined;
  credentials: RequestCredentials | undefined;
  keepalive: boolean | undefined;
}

function recordingFetch(status = 200) {
  const requests: Recorded[] = [];
  let answer = status;
  const fetchImpl = (async (input: RequestInfo | URL, init?: RequestInit) => {
    requests.push({
      url: String(input),
      method: init?.method ?? 'GET',
      body: typeof init?.body === 'string' ? init.body : undefined,
      credentials: init?.credentials,
      keepalive: init?.keepalive,
    });
    return new Response(null, { status: answer });
  }) as typeof fetch;
  return { requests, fetchImpl, answerWith: (s: number) => (answer = s) };
}

function environment(
  fetchImpl: typeof fetch,
  session: WebSessionStatus,
  overrides: Partial<AppAttentionEnvironment> = {},
): AppAttentionEnvironment {
  return {
    browser: true,
    test: false,
    fetchImpl,
    session: async () => session,
    start: startAttentionReporter,
    ...overrides,
  };
}

async function flush() {
  for (let i = 0; i < 5; i += 1) await Promise.resolve();
}

const signedIn: WebSessionStatus = {
  kind: 'signed-in',
  session: { method: 'password', keepSignedIn: false, expiresAt: 0 },
};

describe('starting the attention reporter at app start', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    localStorage.clear();
    sessionStorage.clear();
    resetAppAttentionReporterForTests();
  });
  afterEach(() => {
    window.dispatchEvent(new Event('pagehide'));
    vi.useRealTimers();
    resetAppAttentionReporterForTests();
  });

  it('does nothing during SSR or under a test runner', async () => {
    const r = recordingFetch();
    expect(
      await startAppAttentionReporter(environment(r.fetchImpl, signedIn, { browser: false })),
    ).toBeUndefined();
    resetAppAttentionReporterForTests();
    expect(
      await startAppAttentionReporter(environment(r.fetchImpl, signedIn, { test: true })),
    ).toBeUndefined();
    vi.advanceTimersByTime(ATTENTION_REPORT_INTERVAL_MS * 2);
    await flush();
    expect(r.requests).toEqual([]);
  });

  it('does not start when nobody is signed in', async () => {
    const r = recordingFetch();
    expect(
      await startAppAttentionReporter(environment(r.fetchImpl, { kind: 'signed-out' })),
    ).toBeUndefined();
    vi.advanceTimersByTime(ATTENTION_REPORT_INTERVAL_MS * 2);
    await flush();
    expect(r.requests).toEqual([]);
  });

  it('reports on a daemon whose sign-in state is unknown, once per tab', async () => {
    const r = recordingFetch();
    const env = environment(r.fetchImpl, { kind: 'unknown' });
    const reporter = await startAppAttentionReporter(env);
    expect(reporter).toBeDefined();
    expect(await startAppAttentionReporter(env)).toBe(reporter);
    await flush();
    expect(r.requests).toHaveLength(1);
    expect(r.requests[0]).toMatchObject({
      url: attentionRoute(reporter?.clientId ?? ''),
      method: 'PUT',
      credentials: 'same-origin',
    });
  });

  it('stops on a 401 without navigating, and withdraws on pagehide', async () => {
    const r = recordingFetch();
    const before = window.location.href;
    const reporter = await startAppAttentionReporter(environment(r.fetchImpl, signedIn));
    await flush();
    expect(r.requests.map(q => q.method)).toEqual(['PUT']);

    r.answerWith(401);
    vi.advanceTimersByTime(ATTENTION_REPORT_INTERVAL_MS);
    await flush();
    vi.advanceTimersByTime(ATTENTION_REPORT_INTERVAL_MS * 3);
    await flush();
    // The refused PUT, then the reporter's own withdrawal; nothing after.
    expect(r.requests.map(q => q.method)).toEqual(['PUT', 'PUT', 'DELETE']);
    expect(window.location.href).toBe(before);

    // A fresh start on a live session withdraws on pagehide, with keepalive.
    resetAppAttentionReporterForTests();
    const fresh = recordingFetch();
    const second = await startAppAttentionReporter(environment(fresh.fetchImpl, signedIn));
    await flush();
    window.dispatchEvent(new Event('pagehide'));
    await flush();
    expect(fresh.requests.at(-1)).toMatchObject({
      url: attentionRoute(second?.clientId ?? ''),
      method: 'DELETE',
      keepalive: true,
    });
    expect(reporter?.clientId).toBe(second?.clientId);
  });

  it('never sends the document title, the path or any page content', async () => {
    document.title = 'Secret refactor of the billing module';
    window.history.replaceState(null, '', '/sessions/secret-session-id/files/src/billing.rs');
    document.body.innerHTML = '<main>confidential diff content</main>';
    const r = recordingFetch();
    await startAppAttentionReporter(environment(r.fetchImpl, signedIn));
    await flush();
    window.dispatchEvent(new KeyboardEvent('keydown'));
    vi.advanceTimersByTime(ATTENTION_REPORT_INTERVAL_MS);
    await flush();

    const bodies = r.requests.filter(q => q.method === 'PUT').map(q => q.body ?? '');
    expect(bodies.length).toBeGreaterThan(0);
    for (const body of bodies) {
      expect(body).not.toMatch(/secret|billing|confidential|sessions\//i);
      expect(Object.keys(JSON.parse(body) as object).sort()).toEqual([
        'device_id',
        'device_label',
        'focused',
        'front_end_id',
        'last_input_at',
        'locked',
        'push_subscription_id',
        'surface',
        'visible',
      ]);
    }
    // The URL carries only the route and the random client id.
    for (const q of r.requests) expect(q.url).toMatch(/^\/api\/v1\/ui\/clients\/[0-9a-z-]+$/i);
  });
});
