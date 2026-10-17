/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the Gemini history-RPC timestamp parsers and the backfill
 * sidebar-rank fallback.
 *
 * No mocks: every function under test is pure. The fixtures reproduce the
 * wire shape of real `batchexecute` responses (`)]}'` prefix, length lines,
 * `wrb.fr` envelopes with a JSON-string payload) with neutral content.
 */

import { test, expect } from '@playwright/test';
import {
  assignExchangeTimesToTurns,
  bareGeminiConversationId,
  geminiTimestampToDate,
  mergeGeminiConversationTimes,
  parseBatchExecuteResponse,
  parseGeminiConversationExchangeTimes,
  parseGeminiConversationList,
} from '../gemini/history-rpc.js';
import { applySidebarRankTimes } from '../../backfill-times.js';

/** Wrap a decoded payload the way the server frames it with `rt=c`. */
function batchExecuteBody(rpcId: string, payload: unknown): string {
  const chunk = JSON.stringify([
    ['wrb.fr', rpcId, JSON.stringify(payload), null, null, null, 'generic'],
  ]);
  const trailer = JSON.stringify([
    ['di', 180],
    ['af.httprm', 180, '123', 6],
  ]);
  return `)]}'\n\n${chunk.length}\n${chunk}\n${trailer.length}\n${trailer}\n`;
}

const LIST_PAYLOAD = [
  null,
  'next-page-token',
  [
    ['c_aaa111', 'Newest chat', null, null, null, [1792073770, 937347000], null, null, null, 3],
    ['c_bbb222', 'Older chat', null, null, null, [1782979920, 896518000], null, null, null, 3],
    ['c_ccc333', '  ', null, null, null, null],
    'not-a-row',
  ],
];

test.describe('parseBatchExecuteResponse', () => {
  test('decodes the payload of the requested RPC', () => {
    const body = batchExecuteBody('MaZiqc', LIST_PAYLOAD);
    expect(parseBatchExecuteResponse(body, 'MaZiqc')).toEqual(LIST_PAYLOAD);
  });

  test('returns undefined for another RPC, a null payload, or garbage', () => {
    expect(parseBatchExecuteResponse(batchExecuteBody('MaZiqc', [1]), 'hNvQHb')).toBeUndefined();
    const nullPayload = `)]}'\n\n20\n[["wrb.fr","MaZiqc",null]]\n`;
    expect(parseBatchExecuteResponse(nullPayload, 'MaZiqc')).toBeUndefined();
    expect(parseBatchExecuteResponse('<html>sign in</html>', 'MaZiqc')).toBeUndefined();
    expect(
      parseBatchExecuteResponse('[["wrb.fr","MaZiqc","{not json"]]', 'MaZiqc'),
    ).toBeUndefined();
  });
});

test.describe('geminiTimestampToDate', () => {
  test('converts [seconds, nanos] to millisecond precision', () => {
    expect(geminiTimestampToDate([1792073770, 937347000])?.toISOString()).toBe(
      '2026-10-15T14:16:10.937Z',
    );
    expect(geminiTimestampToDate([1792073770])?.toISOString()).toBe('2026-10-15T14:16:10.000Z');
  });

  test('rejects values that are not plausible times', () => {
    expect(geminiTimestampToDate(null)).toBeUndefined();
    expect(geminiTimestampToDate([3, 0])).toBeUndefined();
    expect(geminiTimestampToDate(['1792073770', 0])).toBeUndefined();
    expect(geminiTimestampToDate([9_999_999_999, 0])).toBeUndefined();
  });
});

test.describe('parseGeminiConversationList', () => {
  test('reads ids, titles, last-activity times and the page token', () => {
    const page = parseGeminiConversationList(LIST_PAYLOAD);
    expect(page.nextPageToken).toBe('next-page-token');
    expect(page.items).toEqual([
      { id: 'c_aaa111', title: 'Newest chat', updatedAt: new Date('2026-10-15T14:16:10.937Z') },
      { id: 'c_bbb222', title: 'Older chat', updatedAt: new Date(1782979920896) },
      { id: 'c_ccc333', title: undefined, updatedAt: undefined },
    ]);
  });

  test('tolerates unexpected shapes', () => {
    expect(parseGeminiConversationList(undefined)).toEqual({ items: [] });
    expect(parseGeminiConversationList([null, null, null])).toEqual({
      items: [],
      nextPageToken: undefined,
    });
  });
});

test.describe('parseGeminiConversationExchangeTimes', () => {
  test('reads one time per exchange, newest first, and the page token', () => {
    const payload = [
      [
        [['c_x', 'r_2'], null, [['second prompt']], [], [1773739620, 305501000]],
        [['c_x', 'r_1'], null, [['first prompt']], [], [1773738649, 143331000]],
        [['c_x', 'r_0'], null, [['no time']], [], null],
      ],
      'older-page',
    ];
    const page = parseGeminiConversationExchangeTimes(payload);
    expect(page.nextPageToken).toBe('older-page');
    expect(page.items.map(d => d?.toISOString())).toEqual([
      '2026-03-17T09:27:00.305Z',
      '2026-03-17T09:10:49.143Z',
      undefined,
    ]);
  });
});

test.describe('mergeGeminiConversationTimes', () => {
  const rpc = parseGeminiConversationList(LIST_PAYLOAD).items;

  test('fills sidebar rows by bare or prefixed id and appends RPC-only rows', () => {
    const merged = mergeGeminiConversationTimes(
      [
        { id: 'bbb222', title: 'Older chat', url: 'https://gemini.google.com/app/bbb222' },
        { id: 'c_aaa111', url: 'https://gemini.google.com/app/aaa111' },
      ],
      rpc,
    );
    expect(merged.map(m => [m.id, m.title, m.updatedAt?.toISOString()])).toEqual([
      ['bbb222', 'Older chat', '2026-07-02T08:12:00.896Z'],
      ['c_aaa111', 'Newest chat', '2026-10-15T14:16:10.937Z'],
      ['ccc333', undefined, undefined],
    ]);
    expect(merged[2].url).toBe('https://gemini.google.com/app/ccc333');
  });

  test('honours the limit and works with an empty sidebar', () => {
    expect(mergeGeminiConversationTimes([], rpc, 1).map(m => m.id)).toEqual(['aaa111']);
    expect(bareGeminiConversationId('c_abc')).toBe('abc');
  });
});

test.describe('assignExchangeTimesToTurns', () => {
  const t1 = new Date('2026-01-01T00:00:00Z');
  const t2 = new Date('2026-01-02T00:00:00Z');

  test('maps each exchange time onto its user and assistant turn', () => {
    expect(
      assignExchangeTimesToTurns(['user', 'assistant', 'user', 'assistant'], [t1, t2]),
    ).toEqual([t1.toISOString(), t1.toISOString(), t2.toISOString(), t2.toISOString()]);
  });

  test('refuses ambiguous shapes', () => {
    expect(assignExchangeTimesToTurns(['user', 'assistant', 'user'], [t1, t2])).toBeUndefined();
    expect(assignExchangeTimesToTurns(['assistant', 'user'], [t1])).toBeUndefined();
    expect(assignExchangeTimesToTurns([], [])).toBeUndefined();
  });
});

test.describe('applySidebarRankTimes', () => {
  const now = new Date('2026-10-16T12:00:00.000Z');

  test('synthesizes descending times in sidebar order when none are known', () => {
    const threads: { updatedAt?: string }[] = [{}, {}, {}];
    expect(applySidebarRankTimes(threads, now)).toBe(true);
    expect(threads.map(t => t.updatedAt)).toEqual([
      '2026-10-16T12:00:00.000Z',
      '2026-10-16T11:59:59.000Z',
      '2026-10-16T11:59:58.000Z',
    ]);
  });

  test('leaves real times alone and never mixes them with synthesized ones', () => {
    const threads: { updatedAt?: string }[] = [{}, { updatedAt: '2025-01-01T00:00:00.000Z' }];
    expect(applySidebarRankTimes(threads, now)).toBe(false);
    expect(threads[0].updatedAt).toBeUndefined();
    expect(applySidebarRankTimes([], now)).toBe(false);
  });
});
