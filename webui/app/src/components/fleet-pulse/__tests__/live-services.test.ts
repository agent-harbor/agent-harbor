/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet pulse's live reads over a scripted fetch: a route the server does
 * not serve is its gap, a served body is accepted, and the activity stream is
 * read as the tray reads it.
 */

import { describe, expect, it, vi } from 'vitest';

import {
  acceptOperatorHistory,
  acceptExecutorCpu,
  acceptResponseTimes,
  waitingFromInbox,
  acceptBalance,
  acceptExecutors,
  acceptHistory,
  acceptRemedies,
  subscribeActivityStream,
} from '../live-services';
import { standInBalance } from '../../../stand-ins/fleet-pulse';

function sseResponse(chunks: string[]): Response {
  const encoder = new TextEncoder();
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const c of chunks) controller.enqueue(encoder.encode(c));
      controller.close();
    },
  });
  return new Response(body, { status: 200, headers: { 'content-type': 'text/event-stream' } });
}

describe('the live reads', () => {
  it('accepts a balance snapshot with the pool any, and nothing else', () => {
    expect(acceptBalance(standInBalance('onTarget'))?.pools[0]?.pool).toBe('any');
    expect(acceptBalance({ pools: [], fleet: {} })).toBeNull();
    expect(acceptBalance({ error: 'not found' })).toBeNull();
  });

  it('reads the history samples with their times', () => {
    const h = acceptHistory({
      from: '2026-11-24T00:00:00Z',
      to: '2026-11-24T01:00:00Z',
      step_seconds: 300,
      pool: 'any',
      samples: [
        {
          at: '2026-11-24T00:00:00Z',
          compute: 4,
          inference: 9,
          backlog: 7,
          throughput: 4,
          state: 'compute',
          running: 4,
          ready: 3,
          waiting_on_operator: 2,
          spare_compute: 0,
        },
      ],
      waste: [{ kind: 'quota_expired', at: '2026-11-24T00:30:00Z', session_hours: 2.5 }],
    });
    expect(h?.samples[0]).toMatchObject({ t: Date.UTC(2026, 10, 24), state: 'compute', ready: 3 });
    expect(h?.waste[0]?.amount).toBe(2.5);
    expect(acceptHistory({})).toBeNull();
  });

  it('reads executor CPU as a share of the cores, offline as a gap', () => {
    const e = acceptExecutors({
      executors: [
        {
          executor: 'build-01',
          ownership: 'owned',
          cores: 16,
          samples: [
            { at: '2026-11-24T00:00:00Z', busy_cores: 8, sessions: 2 },
            { at: '2026-11-24T00:05:00Z', busy_cores: null, sessions: null },
          ],
        },
      ],
    });
    expect(e?.[0]?.points.map(p => p.v)).toEqual([0.5, null]);
    // A history without the executors detail is the executor gap.
    expect(acceptExecutors({ samples: [] })).toBeNull();
  });

  it('reads a remedy whose href is null (no page yet) as having no link', () => {
    // FBAL-M4 serves `"href": null` until the remedy page is specified.
    const read = acceptRemedies({
      items: [
        {
          id: 'rem_01JD0000000000000000000004',
          kind: 'operator',
          action: 'operator.delegate',
          pool: 'any',
          summary: 'Make Agent Harbor more autonomous by letting the manager answer',
          runs_inline: false,
          href: null,
        },
        { id: 'rem_delegate', kind: 'operator', summary: 'With a page', href: '/settings' },
      ],
    });
    expect(read?.map(r => r.href)).toEqual([null, '/settings']);
  });

  it('lists a remedy only with its summary line', () => {
    expect(
      acceptRemedies({
        items: [
          { id: 'rem_1', kind: 'backlog', summary: 'Review 2 plans', href: '/' },
          { id: 'rem_2', kind: 'compute' },
        ],
      }),
    ).toHaveLength(1);
  });
});

describe('the waiting, response-time and CPU reads', () => {
  it('counts each waiting session once and finds the longest wait', () => {
    const item = (id: string, enteredAt: string) => ({ session: { id }, enteredAt }) as never;
    expect(
      waitingFromInbox([
        item('s1', '2026-11-24T10:00:00Z'),
        item('s1', '2026-11-24T09:00:00Z'),
        item('s2', '2026-11-24T10:05:00Z'),
      ]),
    ).toEqual({ sessions: 2, oldestEnteredAt: Date.UTC(2026, 10, 24, 9) });
  });

  it('accepts the response-time statistic, a null median with no answers', () => {
    expect(
      acceptResponseTimes({
        window_seconds: 86400,
        count: 0,
        median_seconds: null,
        p90_seconds: null,
      }),
    ).toEqual({
      window_seconds: 86400,
      count: 0,
      median_seconds: null,
      p90_seconds: null,
    });
    expect(acceptResponseTimes({ error: 'not found' })).toBeNull();
  });

  it('accepts executor CPU rows and drops rows without their numbers', () => {
    const rows = acceptExecutorCpu({
      executors: [
        {
          executor: 'build-01',
          cores: 16,
          cpu_util: 0.7,
          load1: 11.2,
          psi_cpu_some: 0.02,
          steal: null,
          online: true,
        },
        { executor: 'mac-01', cores: 10, cpu_util: 0.5, load1: 5.1 },
        { executor: 'broken', cores: 8 },
      ],
    });
    expect(rows?.map(r => [r.executor, r.psi_cpu_some])).toEqual([
      ['build-01', 0.02],
      ['mac-01', null],
    ]);
    expect(acceptExecutorCpu({})).toBeNull();
  });
});

describe('the response-time history (G7)', () => {
  it('reads the spec shape: per step the count, the latencies and who answered', () => {
    const h = acceptOperatorHistory({
      steps: [
        {
          at: '2026-11-24T09:00:00Z',
          count: 4,
          median_seconds: 260,
          p90_seconds: 830,
          present_median_seconds: 220,
          by_responder: { operator: 4, manager: 3, auto_answer: 1 },
        },
        {
          at: '2026-11-24T10:00:00Z',
          count: 0,
          median_seconds: null,
          p90_seconds: null,
          present_median_seconds: null,
        },
      ],
    });
    expect(h?.p50.map(p => p.v)).toEqual([260, null]);
    expect(h?.present_p50[0]).toEqual({ t: Date.UTC(2026, 10, 24, 9), v: 220 });
    expect(h?.by_responder[0]).toMatchObject({ operator: 4, manager: 3, auto_answer: 1 });
    expect(h?.by_responder[1]).toMatchObject({ operator: 0, manager: 0, auto_answer: 0 });
    expect(h?.target_seconds).toBeNull();
    // The old draft's shape is not this endpoint's.
    expect(acceptOperatorHistory({ hours: [] })).toBeNull();
  });
});

describe('the activity stream', () => {
  it('reads frames split across chunks', async () => {
    const frames: number[] = [];
    const fetchImpl = vi.fn(async () =>
      sseResponse([
        'data: {"activeAgents":2,"tokensPerSec":10,',
        '"targetTokensPerSec":0}\n\ndata: {"activeAgents":3,"tokensPerSec":11,"targetTokensPerSec":0}\n\n',
      ]),
    ) as unknown as typeof fetch;
    const stop = subscribeActivityStream(fetchImpl, {
      frame: f => frames.push(f.activeAgents),
      unavailable: () => {},
      disconnected: () => {},
    });
    await vi.waitFor(() => expect(frames).toEqual([2, 3]));
    stop();
    expect(fetchImpl).toHaveBeenCalledWith('/api/v1/metrics/tokens?scope=fleet', expect.anything());
  });

  it('is unavailable on a server without tray metrics, and does not retry', async () => {
    const unavailable = vi.fn();
    const fetchImpl = vi.fn(
      async () => new Response('', { status: 501 }),
    ) as unknown as typeof fetch;
    const stop = subscribeActivityStream(fetchImpl, {
      frame: () => {},
      unavailable,
      disconnected: () => {},
    });
    await vi.waitFor(() => expect(unavailable).toHaveBeenCalledOnce());
    stop();
    expect(fetchImpl).toHaveBeenCalledTimes(1);
  });
});
