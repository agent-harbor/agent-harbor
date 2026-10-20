/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for `pageFetchTexts`, the in-page fetcher the chat-history backfill
 * uses for provider JSON endpoints.
 *
 * It runs in real headless Chromium against a real HTTP server on the
 * loopback interface, so retries, `Retry-After` handling, one-at-a-time
 * sending and verbatim bodies are exercised over an actual network stack. No mocks: the
 * server is a plain `node:http` listener that plays the provider's role
 * (rate-limiting the first attempts, as ChatGPT does under bursts).
 */

import { test, expect } from '@playwright/test';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import type { Browser, Page } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import {
  pageFetchTexts,
  type PacingConfig,
  type PacingState,
} from '../../chat-history/page-fetch.js';

/** No spacing and short backoffs: these tests are about results, not timing
 * (`chat-history-paced-reads.test.ts` asserts the timing). */
const FAST: PacingConfig = {
  spacingMs: 0,
  spacingJitter: 0,
  maxAttempts: 4,
  backoffBaseMs: 10,
  backoffCapMs: 50,
  retryJitterMs: 1,
  retryAfterCeilingSecs: 900,
  timeoutMs: 5000,
};
const FRESH: PacingState = { lastStartMs: 0, saw429: false };

test.describe('pageFetchTexts (real Chromium, real HTTP)', () => {
  let server: Server;
  let browser: Browser;
  let page: Page;
  let origin: string;
  const attempts = new Map<string, number>();
  let inFlight = 0;
  let maxInFlight = 0;
  /** `Date.now()` at each arrival and each answer, per URL. */
  const arrivals = new Map<string, number[]>();
  const answers = new Map<string, number[]>();

  test.beforeAll(async () => {
    server = createServer((req, res) => {
      const url = req.url ?? '/';
      const n = (attempts.get(url) ?? 0) + 1;
      attempts.set(url, n);
      arrivals.set(url, [...(arrivals.get(url) ?? []), Date.now()]);
      inFlight++;
      maxInFlight = Math.max(maxInFlight, inFlight);
      let body = '';
      req.on('data', chunk => (body += chunk));
      req.on('end', () => {
        setTimeout(() => {
          inFlight--;
          answers.set(url, [...(answers.get(url) ?? []), Date.now()]);
          if (url === '/') {
            res
              .writeHead(200, { 'Content-Type': 'text/html' })
              .end('<!doctype html><title>t</title>');
          } else if (url === '/limited' && n < 3) {
            res.writeHead(429, { 'Retry-After': '0' }).end('slow down');
          } else if (url === '/limited') {
            res
              .writeHead(200, { 'Content-Type': 'application/json' })
              .end('{"ok":true,  "spacing":"kept"}');
          } else if (url === '/dated' && n === 1) {
            // An HTTP-date `Retry-After` (IMF-fixdate), two seconds ahead.
            res
              .writeHead(429, { 'Retry-After': new Date(Date.now() + 2000).toUTCString() })
              .end('slow down');
          } else if (url === '/dated-far') {
            res
              .writeHead(429, { 'Retry-After': new Date(Date.now() + 3_600_000).toUTCString() })
              .end('slow down');
          } else if (url === '/limited-5') {
            res.writeHead(429, { 'Retry-After': '5' }).end('slow down');
          } else if (url === '/limited-0') {
            res.writeHead(429, { 'Retry-After': '0' }).end('slow down');
          } else if (url === '/forbidden') {
            res.writeHead(403).end('forbidden');
          } else if (url === '/unavailable') {
            res.writeHead(503).end('down');
          } else if (url === '/missing') {
            res.writeHead(404).end('nope');
          } else if (url === '/echo') {
            res.writeHead(200, { 'Content-Type': 'application/json' }).end(
              JSON.stringify({
                method: req.method,
                type: req.headers['content-type'],
                extra: req.headers['x-extra'],
                body,
              }),
            );
          } else {
            res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify({ url }));
          }
        }, 30);
      });
    });
    await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
    origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
    browser = await launchTestBrowser();
    page = await browser.newPage();
    await page.goto(`${origin}/`);
  });

  test.afterAll(async () => {
    await browser?.close();
    await new Promise<void>(resolve => server.close(() => resolve()));
  });

  test('retries rate-limited requests and returns bodies verbatim', async () => {
    const { results, throttleStop } = await page.evaluate(pageFetchTexts, {
      requests: [
        { key: 'a', url: '/limited' },
        { key: 'b', url: '/missing' },
        {
          key: 'c',
          url: '/echo',
          method: 'POST' as const,
          jsonBody: '{"ids":[1]}',
          headers: { 'X-Extra': 'yes' },
        },
      ],
      pacing: FAST,
      state: FRESH,
    });
    expect(throttleStop).toBeUndefined();
    expect(results[0]).toEqual({ key: 'a', status: 200, text: '{"ok":true,  "spacing":"kept"}' });
    expect(attempts.get('/limited')).toBe(3);
    // A 404 is final: no retry.
    expect(results[1]).toEqual({ key: 'b', status: 404, error: 'HTTP 404' });
    expect(attempts.get('/missing')).toBe(1);
    expect(JSON.parse(results[2].text ?? '{}')).toEqual({
      method: 'POST',
      type: 'application/json',
      extra: 'yes',
      body: '{"ids":[1]}',
    });
  });

  test('sends one request at a time and keeps result order', async () => {
    maxInFlight = 0;
    const requests = Array.from({ length: 9 }, (_, i) => ({ key: `k${i}`, url: `/item/${i}` }));
    const { results } = await page.evaluate(pageFetchTexts, {
      requests,
      pacing: { ...FAST, maxAttempts: 1 },
      state: FRESH,
    });
    expect(results.map(r => r.key)).toEqual(requests.map(r => r.key));
    expect(results.map(r => JSON.parse(r.text ?? '{}').url)).toEqual(requests.map(r => r.url));
    expect(maxInFlight).toBe(1);
  });

  test('a 5xx that runs out of attempts is an ordinary failure, and the batch goes on', async () => {
    const batch = await page.evaluate(pageFetchTexts, {
      requests: [
        { key: 'x', url: '/unavailable' },
        { key: 'y', url: '/item/after' },
      ],
      pacing: { ...FAST, maxAttempts: 2 },
      state: FRESH,
    });
    expect(batch.results).toEqual([
      { key: 'x', status: 503, error: 'HTTP 503' },
      { key: 'y', status: 200, text: JSON.stringify({ url: '/item/after' }) },
    ]);
    expect(attempts.get('/unavailable')).toBe(2);
    expect(batch.throttleStop).toBeUndefined();
  });

  test('a 429 on the last attempt stops the batch as throttled', async () => {
    attempts.delete('/limited');
    const batch = await page.evaluate(pageFetchTexts, {
      requests: [
        { key: 'x', url: '/limited' },
        { key: 'never', url: '/item/never' },
      ],
      pacing: { ...FAST, maxAttempts: 2 },
      state: FRESH,
    });
    expect(batch.results).toEqual([{ key: 'x', status: 429, error: 'HTTP 429' }]);
    expect(batch.throttleStop).toEqual({ status: 429, retryAfterSecs: 0 });
    expect(batch.state.saw429).toBe(true);
    expect(attempts.get('/item/never')).toBeUndefined();
  });

  test('honours an HTTP-date Retry-After, and stops on one past the ceiling', async () => {
    const batch = await page.evaluate(pageFetchTexts, {
      requests: [{ key: 'd', url: '/dated' }],
      pacing: FAST,
      state: FRESH,
    });
    expect(batch.results).toEqual([
      { key: 'd', status: 200, text: JSON.stringify({ url: '/dated' }) },
    ]);
    expect(attempts.get('/dated')).toBe(2);
    // The date names a whole second 1 to 2 s ahead; FAST's own backoff is 10 ms.
    const wait = arrivals.get('/dated')![1] - answers.get('/dated')![0];
    expect(wait).toBeGreaterThanOrEqual(900);

    const far = await page.evaluate(pageFetchTexts, {
      requests: [
        { key: 'f', url: '/dated-far' },
        { key: 'never', url: '/item/never-after-date' },
      ],
      pacing: FAST,
      state: FRESH,
    });
    expect(far.results).toEqual([{ key: 'f', status: 429, error: 'HTTP 429' }]);
    expect(far.throttleStop?.status).toBe(429);
    expect(far.throttleStop?.retryAfterSecs).toBeGreaterThanOrEqual(3598);
    expect(far.throttleStop?.retryAfterSecs).toBeLessThanOrEqual(3600);
    expect(attempts.get('/dated-far')).toBe(1);
    expect(attempts.get('/item/never-after-date')).toBeUndefined();
  });

  test('a 403 is final, and a throttle stop once an earlier call saw a 429', async () => {
    const plain = await page.evaluate(pageFetchTexts, {
      requests: [
        { key: 'x', url: '/forbidden' },
        { key: 'y', url: '/item/after-403' },
      ],
      pacing: FAST,
      state: FRESH,
    });
    expect(plain.results).toEqual([
      { key: 'x', status: 403, error: 'HTTP 403' },
      { key: 'y', status: 200, text: JSON.stringify({ url: '/item/after-403' }) },
    ]);
    expect(plain.throttleStop).toBeUndefined();
    expect(attempts.get('/forbidden')).toBe(1);

    // `throttledEarlier` reaches the page as `saw429` in the carried state.
    const earlier = await page.evaluate(pageFetchTexts, {
      requests: [
        { key: 'x', url: '/forbidden' },
        { key: 'never', url: '/item/never-after-403' },
      ],
      pacing: FAST,
      state: { lastStartMs: 0, saw429: true },
    });
    expect(earlier.results).toEqual([{ key: 'x', status: 403, error: 'HTTP 403' }]);
    expect(earlier.throttleStop).toEqual({ status: 403 });
    expect(attempts.get('/forbidden')).toBe(2);
    expect(attempts.get('/item/never-after-403')).toBeUndefined();
  });

  test('the deadline: a 429 retry that does not fit is a throttle stop, other work is out of time', async () => {
    const startedAt = Date.now();
    const stop = await page.evaluate(pageFetchTexts, {
      requests: [
        { key: 'r', url: '/limited-5' },
        { key: 'never', url: '/item/never-after-deadline' },
      ],
      pacing: FAST,
      state: FRESH,
      deadlineMs: Date.now() + 1500,
    });
    expect(stop.results).toEqual([{ key: 'r', status: 429, error: 'HTTP 429' }]);
    // The wait that did not fit: Retry-After plus at most FAST's 1 ms jitter.
    expect(stop.throttleStop).toEqual({ status: 429, retryAfterSecs: 5 });
    expect(stop.outOfTime).toBeUndefined();
    expect(attempts.get('/limited-5')).toBe(1);
    expect(Date.now() - startedAt).toBeLessThan(1500);

    // The backoff fits, but the spacing after it would cross the deadline:
    // still a throttle stop for a 429, whose window is the wait slept.
    const spaced = await page.evaluate(pageFetchTexts, {
      requests: [
        { key: 'z', url: '/limited-0' },
        { key: 'never', url: '/item/never-after-spacing' },
      ],
      pacing: { ...FAST, spacingMs: 2000 },
      state: FRESH,
      deadlineMs: Date.now() + 1000,
    });
    expect(spaced.results).toEqual([{ key: 'z', status: 429, error: 'HTTP 429' }]);
    expect(spaced.throttleStop).toEqual({ status: 429, retryAfterSecs: 1 });
    expect(spaced.outOfTime).toBeUndefined();
    expect(attempts.get('/limited-0')).toBe(1);
    expect(attempts.get('/item/never-after-spacing')).toBeUndefined();

    // The spacing before the second request would cross the deadline.
    const late = await page.evaluate(pageFetchTexts, {
      requests: [
        { key: 'a', url: '/item/before-deadline' },
        { key: 'b', url: '/item/past-deadline' },
      ],
      pacing: { ...FAST, spacingMs: 2000 },
      state: FRESH,
      deadlineMs: Date.now() + 1000,
    });
    expect(late.results).toEqual([
      { key: 'a', status: 200, text: JSON.stringify({ url: '/item/before-deadline' }) },
    ]);
    expect(late.outOfTime).toBe(true);
    expect(late.throttleStop).toBeUndefined();
    expect(attempts.get('/item/past-deadline')).toBeUndefined();

    // A 5xx whose retry does not fit is a failure, out of time, not a stop.
    const down = await page.evaluate(pageFetchTexts, {
      requests: [
        { key: 'u', url: '/unavailable' },
        { key: 'never', url: '/item/never-after-503' },
      ],
      pacing: { ...FAST, backoffBaseMs: 5000, backoffCapMs: 5000 },
      state: FRESH,
      deadlineMs: Date.now() + 1000,
    });
    expect(down.results).toEqual([{ key: 'u', status: 503, error: 'HTTP 503' }]);
    expect(down.outOfTime).toBe(true);
    expect(down.throttleStop).toBeUndefined();
    expect(attempts.get('/item/never-after-503')).toBeUndefined();
  });
});
