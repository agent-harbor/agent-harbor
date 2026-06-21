/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Regression coverage for the Electron main-process tray metrics feed.
 */

import { test, expect } from '@playwright/test';
import {
  TrayMetricsFeed,
  consumeTrayMetricsSse,
  parseTrayActivityPayload,
  trayMetricsUrl,
  type TrayActivitySink,
} from '../tray-metrics-feed';
import type { TrayActivity } from '../tray-activity';

const ACTIVITY_JSON = JSON.stringify({
  activeAgents: 2,
  tokensPerSec: 19.5,
  targetTokensPerSec: 20,
  idleSinceMs: null,
  rateHistory: [0, 8, 19.5],
});

test.describe('tray metrics feed parsing', () => {
  test('parses the daemon camelCase TrayActivity payload', () => {
    expect(parseTrayActivityPayload(ACTIVITY_JSON)).toEqual({
      activeAgents: 2,
      tokensPerSec: 19.5,
      targetTokensPerSec: 20,
      idleSinceMs: null,
      rateHistory: [0, 8, 19.5],
    });
  });

  test('rejects snake_case payloads instead of silently rendering stale contract data', () => {
    expect(() =>
      parseTrayActivityPayload(
        JSON.stringify({
          active_agents: 2,
          tokens_per_sec: 19.5,
          target_tokens_per_sec: 20,
        }),
      ),
    ).toThrow(/activeAgents/);
  });

  test('consumes split SSE frames and ignores non-data keepalive frames', async () => {
    const frames: TrayActivity[] = [];
    const response = responseFromChunks([
      ': keep-alive\n\n',
      `event: message\ndata: ${ACTIVITY_JSON.slice(0, 24)}`,
      `${ACTIVITY_JSON.slice(24)}\n\n`,
    ]);

    await consumeTrayMetricsSse(response, activity => frames.push(activity));

    expect(frames).toHaveLength(1);
    expect(frames[0]?.activeAgents).toBe(2);
    expect(frames[0]?.tokensPerSec).toBe(19.5);
  });
});

test.describe('TrayMetricsFeed', () => {
  test('subscribes to /api/v1/metrics/tokens and publishes frames to the tray sink', async () => {
    const updates: Array<TrayActivity | null> = [];
    let requestedUrl = '';
    let requestedAcceptHeader: HeadersInit | undefined;
    let resolveFirstUpdate: () => void = () => undefined;
    const firstUpdate = new Promise<void>(resolve => {
      resolveFirstUpdate = resolve;
    });
    const sink: TrayActivitySink = activity => {
      updates.push(activity);
      if (activity) resolveFirstUpdate();
    };
    const feed = new TrayMetricsFeed(sink, {
      fetchImpl: (async (input, init) => {
        requestedUrl = String(input);
        requestedAcceptHeader = init?.headers;
        return responseFromChunks([`data: ${ACTIVITY_JSON}\n\n`]);
      }) as typeof fetch,
      setTimeoutImpl: captureOnlySetTimeout(),
      clearTimeoutImpl: (() => undefined) as typeof clearTimeout,
      reconnectDelayMs: 1,
      logger: quietLogger,
    });

    feed.start('http://127.0.0.1:9080/');
    try {
      await firstUpdate;
    } finally {
      feed.stop();
    }

    expect(requestedUrl).toBe('http://127.0.0.1:9080/api/v1/metrics/tokens');
    expect(requestedAcceptHeader).toEqual({ accept: 'text/event-stream' });
    expect(updates[0]).toMatchObject({
      activeAgents: 2,
      tokensPerSec: 19.5,
      targetTokensPerSec: 20,
    });
  });

  test('builds a stable metrics URL from WebUI base URLs', () => {
    expect(trayMetricsUrl('http://localhost:3001/')).toBe(
      'http://localhost:3001/api/v1/metrics/tokens',
    );
    expect(trayMetricsUrl('http://[::1]:3001')).toBe('http://[::1]:3001/api/v1/metrics/tokens');
  });
});

const quietLogger: Pick<Console, 'log' | 'warn' | 'error'> = {
  log: () => undefined,
  warn: () => undefined,
  error: () => undefined,
};

function responseFromChunks(chunks: string[]): Response {
  const encoder = new TextEncoder();
  let nextChunk = 0;
  const body = new ReadableStream<Uint8Array>({
    pull(controller) {
      if (nextChunk >= chunks.length) {
        controller.close();
        return;
      }
      controller.enqueue(encoder.encode(chunks[nextChunk]));
      nextChunk += 1;
    },
  });
  return new Response(body, {
    status: 200,
    headers: { 'content-type': 'text/event-stream' },
  });
}

function captureOnlySetTimeout(): typeof setTimeout {
  return ((callback: () => void) => {
    void callback;
    return 0 as unknown as ReturnType<typeof setTimeout>;
  }) as typeof setTimeout;
}
