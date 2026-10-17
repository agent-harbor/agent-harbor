/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for `pageFetchTexts`, the in-page fetcher the chat-history backfill
 * uses for provider JSON endpoints.
 *
 * It runs in real headless Chromium against a real HTTP server on the
 * loopback interface, so retries, `Retry-After` handling, concurrency and
 * verbatim bodies are exercised over an actual network stack. No mocks: the
 * server is a plain `node:http` listener that plays the provider's role
 * (rate-limiting the first attempts, as ChatGPT does under bursts).
 */

import { test, expect } from '@playwright/test';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import type { Browser, Page } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import { pageFetchTexts } from '../../chat-history/page-fetch.js';

test.describe('pageFetchTexts (real Chromium, real HTTP)', () => {
  let server: Server;
  let browser: Browser;
  let page: Page;
  let origin: string;
  const attempts = new Map<string, number>();
  let inFlight = 0;
  let maxInFlight = 0;

  test.beforeAll(async () => {
    server = createServer((req, res) => {
      const url = req.url ?? '/';
      const n = (attempts.get(url) ?? 0) + 1;
      attempts.set(url, n);
      inFlight++;
      maxInFlight = Math.max(maxInFlight, inFlight);
      let body = '';
      req.on('data', chunk => (body += chunk));
      req.on('end', () => {
        setTimeout(() => {
          inFlight--;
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
    const results = await page.evaluate(pageFetchTexts, {
      requests: [
        { key: 'a', url: '/limited' },
        { key: 'b', url: '/missing' },
        {
          key: 'c',
          url: '/echo',
          method: 'POST',
          jsonBody: '{"ids":[1]}',
          headers: { 'X-Extra': 'yes' },
        },
      ],
      concurrency: 2,
      maxAttempts: 4,
      timeoutMs: 5000,
    });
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

  test('bounds concurrency and keeps result order', async () => {
    maxInFlight = 0;
    const requests = Array.from({ length: 9 }, (_, i) => ({ key: `k${i}`, url: `/item/${i}` }));
    const results = await page.evaluate(pageFetchTexts, {
      requests,
      concurrency: 3,
      maxAttempts: 1,
      timeoutMs: 5000,
    });
    expect(results.map(r => r.key)).toEqual(requests.map(r => r.key));
    expect(results.map(r => JSON.parse(r.text ?? '{}').url)).toEqual(requests.map(r => r.url));
    expect(maxInFlight).toBeLessThanOrEqual(3);
  });

  test('gives up after the last attempt', async () => {
    attempts.delete('/limited');
    const [result] = await page.evaluate(pageFetchTexts, {
      requests: [{ key: 'x', url: '/limited' }],
      concurrency: 1,
      maxAttempts: 2,
      timeoutMs: 5000,
    });
    expect(result).toEqual({ key: 'x', status: 429, error: 'HTTP 429' });
  });
});
