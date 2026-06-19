/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Usage adapter regression tests for Claude and Gemini.
 */

import { test, expect } from '@playwright/test';
import type { Browser, BrowserContext, Page } from 'playwright';
import * as http from 'http';
import type { IncomingMessage, ServerResponse } from 'http';
import type { AddressInfo } from 'net';
import type { Socket } from 'net';
import { ClaudeAdapter } from '../claude/index.js';
import { GeminiAdapter } from '../gemini/index.js';
import { usageRecordToJson } from '../types.js';
import { launchTestBrowser } from './test-browser-utils.js';

interface MockServer {
  baseUrl: string;
  close: () => Promise<void>;
}

async function startUsageServer(mode: 'normal' | 'drift'): Promise<MockServer> {
  const sockets = new Set<Socket>();
  const server = http.createServer((req: IncomingMessage, res: ServerResponse) => {
    const url = req.url ?? '/';
    if (url === '/claude' || url === '/') {
      html(res, '<!doctype html><title>Claude</title><body>ok</body>');
      return;
    }
    if (url === '/settings/usage' || url === '/claude/settings/usage') {
      html(res, mode === 'normal' ? claudeUsageHtml() : claudeDriftHtml());
      return;
    }
    if (url === '/gemini') {
      html(res, '<!doctype html><title>Gemini</title><body>ok</body>');
      return;
    }
    if (url === '/v1internal:retrieveUserQuota') {
      json(res, mode === 'normal' ? geminiQuotaPayload() : geminiQuotaDriftPayload());
      return;
    }
    res.writeHead(404);
    res.end('not found');
  });
  server.on('connection', socket => {
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket));
  });

  return new Promise(resolve => {
    server.listen(0, '127.0.0.1', () => {
      const address = server.address() as AddressInfo;
      resolve({
        baseUrl: `http://127.0.0.1:${address.port}`,
        close: () =>
          new Promise<void>((resolveClose, reject) => {
            for (const socket of sockets) {
              socket.destroy();
            }
            server.close(error => (error ? reject(error) : resolveClose()));
          }),
      });
    });
  });
}

function html(res: ServerResponse, body: string): void {
  res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', Connection: 'close' });
  res.end(body);
}

function json(res: ServerResponse, body: unknown): void {
  const encoded = JSON.stringify(body);
  res.writeHead(200, {
    'Content-Type': 'application/json',
    'Content-Length': Buffer.byteLength(encoded),
    Connection: 'close',
  });
  res.end(encoded);
}

function claudeUsageHtml(): string {
  return `
    <!doctype html>
    <title>Usage</title>
    <main data-testid="usage-page" data-tier="pro">
      <section
        data-testid="usage-meter"
        data-model="session"
        data-messages-used="12"
        data-messages-limit="45"
        data-window-seconds="18000"
        data-window-reset-at="2026-06-19T12:00:00Z">
        Current session 12 of 45 messages used in a 5 hour window.
      </section>
    </main>
  `;
}

function claudeDriftHtml(): string {
  return '<!doctype html><title>Usage</title><main data-testid="usage-page">No meters</main>';
}

function geminiQuotaPayload(): unknown {
  return {
    quota: {
      messages_used: 7,
      messages_limit: 25,
      window_seconds: 18000,
      window_reset_at: '2026-06-19T12:30:00Z',
      tier: 'ai-pro',
      model_breakdown: [
        {
          model: 'gemini-2.5-pro',
          messages_used: 7,
          messages_limit: 25,
          window_seconds: 18000,
          window_reset_at: '2026-06-19T12:30:00Z',
        },
      ],
    },
  };
}

function geminiQuotaDriftPayload(): unknown {
  return {
    quota: {
      messages_used: 7,
      messages_limit: 25,
      window_seconds: 18000,
      model_breakdown: [{ unexpected: true }],
    },
  };
}

test.describe('Usage adapters', () => {
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;

  test.beforeAll(async () => {
    browser = await launchTestBrowser();
  });

  test.afterAll(async () => {
    await browser.close();
  });

  test.beforeEach(async () => {
    context = await browser.newContext();
    page = await context.newPage();
  });

  test.afterEach(async () => {
    await context.close();
  });

  test('e2e_usage_claude_adapter_returns_window', async () => {
    const server = await startUsageServer('normal');
    try {
      await page.goto(`${server.baseUrl}/claude`);
      const usage = await new ClaudeAdapter().getUsageInfo(page.mainFrame());
      expect(usage.messages_used).toBeGreaterThanOrEqual(0);
      expect(usage.messages_limit).toBe(45);
      expect(usage.window_seconds).toBeGreaterThan(0);
      expect(usage.model_breakdown[0].model).toBe('session');
      expect(usageRecordToJson(usage).messages_used).toBe(12);
    } finally {
      await server.close();
    }
  });

  test('e2e_usage_gemini_adapter_returns_window', async () => {
    const server = await startUsageServer('normal');
    try {
      await page.goto(`${server.baseUrl}/gemini`);
      const usage = await new GeminiAdapter().getUsageInfo(page.mainFrame());
      expect(usage.messages_used).toBeGreaterThanOrEqual(0);
      expect(usage.messages_limit).toBe(25);
      expect(usage.window_seconds).toBeGreaterThan(0);
      expect(usage.model_breakdown[0].model).toBe('gemini-2.5-pro');
    } finally {
      await server.close();
    }
  });

  test('e2e_usage_adapter_dom_drift_typed_error', async () => {
    const server = await startUsageServer('drift');
    try {
      await page.goto(`${server.baseUrl}/claude`);
      await expect(new ClaudeAdapter().getUsageInfo(page.mainFrame())).rejects.toMatchObject({
        code: 'USAGE_DOM_DRIFT',
      });

      await page.goto(`${server.baseUrl}/gemini`);
      await expect(new GeminiAdapter().getUsageInfo(page.mainFrame())).rejects.toMatchObject({
        code: 'USAGE_DOM_DRIFT',
      });
    } finally {
      await server.close();
    }
  });
});
