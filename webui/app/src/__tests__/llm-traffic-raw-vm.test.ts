/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM view's pure functions (specs/LLM-Traffic-Visualizer.md
 * § "WebUI redesign: the LLM view", "Observed by"): `turnDelta`,
 * `messageDiff`, `sseEvents`, `visibleTotals`, `promptTokens` and the
 * traffic filter spec, over provider-shaped wire data.
 */

import { describe, expect, it } from 'vitest';

import type {
  LlmTrafficConversation,
  LlmTrafficExchangeDetail,
  LlmTrafficExchangeSummary,
  LlmTrafficThread,
} from '@agent-harbor/rest-client';
import {
  cycleThread,
  hasTerm,
  nextSort,
  parseTrafficQuery,
  promptTokens,
  relatedRows,
  rowMatches,
  sortRows,
  toggleTerm,
  totalsLine,
  trafficFilterSpec,
  trafficRows,
  visibleColumns,
  visibleTotals,
} from '~/viewmodel/llm-traffic-table';
import {
  collapseSseEvents,
  diffSummary,
  lineDiff,
  messageDiff,
  rewriteReason,
  sseEvents,
  turnDelta,
} from '~/viewmodel/llm-traffic-turn';

const T0 = 1_762_246_800_000;

function summary(
  id: string,
  seq: number,
  threadId: string,
  extra: { [K in keyof LlmTrafficExchangeSummary]?: LlmTrafficExchangeSummary[K] | undefined } = {},
): LlmTrafficExchangeSummary {
  const out: Record<string, unknown> = {
    id,
    seq,
    eventCursor: seq,
    startedAtMs: T0 + seq * 1000,
    respondedAtMs: T0 + seq * 1000 + 200,
    endedAtMs: T0 + seq * 1000 + 900,
    durationMs: 900,
    timingPrecision: 'ms',
    transport: 'http',
    method: 'POST',
    host: 'api.anthropic.com',
    path: '/v1/messages',
    status: 200,
    state: 'complete',
    inference: true,
    api: 'anthropic-messages',
    model: 'claude-sonnet-4-5',
    stream: true,
    usage: { inputTokens: 100, cacheReadTokens: 9_000, cacheWriteTokens: 900, outputTokens: 50 },
    route: 'api.anthropic.com/v1/messages',
    threadId,
    messageCount: seq,
    toolResults: 0,
    preview: `preview ${id}`,
    requestBytes: 1000,
    responseBytes: 500,
    redactions: 0,
    bodies: 'captured',
    costUsd: 0.01,
    ...extra,
  };
  // An `undefined` in `extra` removes the field, as the wire omits it.
  return Object.fromEntries(
    Object.entries(out).filter(([, value]) => value !== undefined),
  ) as unknown as LlmTrafficExchangeSummary;
}

const THREADS: LlmTrafficThread[] = [
  {
    id: 't-main',
    label: 'main',
    kind: 'main',
    lane: 0,
    firstSeq: 1,
    lastSeq: 4,
    exchangeCount: 3,
    forkExact: false,
  },
  {
    id: 't-sub',
    label: 'sub-agent 1',
    kind: 'subagent',
    lane: 1,
    firstSeq: 2,
    lastSeq: 2,
    exchangeCount: 1,
    forkExact: true,
  },
  {
    id: 'other',
    label: 'other',
    kind: 'other',
    lane: 2,
    firstSeq: 5,
    lastSeq: 5,
    exchangeCount: 1,
    forkExact: false,
  },
];

const text = (t: string) => ({ kind: 'text' as const, text: t });
function conversation(
  messages: [string, string][],
  system = 'You are the agent.',
): LlmTrafficConversation {
  return {
    system: [text(system)],
    tools: [{ name: 'Bash' }],
    messages: messages.map(([role, t]) => ({ role, blocks: [text(t)] })),
    params: {},
  };
}
function detail(
  s: LlmTrafficExchangeSummary,
  c?: LlmTrafficConversation,
): LlmTrafficExchangeDetail {
  return { summary: s, ...(c ? { conversation: c } : {}) };
}

describe('promptTokens', () => {
  it('adds the cached parts to an Anthropic input, and takes an OpenAI input whole', () => {
    expect(
      promptTokens(
        { inputTokens: 100, cacheReadTokens: 9000, cacheWriteTokens: 900 },
        'anthropic-messages',
      ),
    ).toEqual({
      total: 10_000,
      cached: 9000,
      written: 900,
    });
    expect(promptTokens({ inputTokens: 5000, cacheReadTokens: 4000 }, 'openai-responses')).toEqual({
      total: 5000,
      cached: 4000,
      written: 0,
    });
    expect(promptTokens(undefined, 'anthropic-messages')).toBeUndefined();
  });
});

describe('turnDelta', () => {
  const before = conversation([
    ['user', 'Fix the parser'],
    ['assistant', 'Running the tests'],
    ['user', 'tests: 3 failed'],
  ]);
  const grown = conversation([
    ['user', 'Fix the parser'],
    ['assistant', 'Running the tests'],
    ['user', 'tests: 3 failed'],
    ['assistant', 'Editing parser.rs'],
    ['user', 'edited'],
    ['user', '<system-reminder>todo</system-reminder>'],
  ]);

  it('is what the request added after the echo of the previous response', () => {
    const delta = turnDelta(
      detail(summary('a', 1, 't-main'), before),
      detail(summary('b', 3, 't-main'), grown),
    );
    expect(delta.previousId).toBe('a');
    expect(delta.rewritten).toBe(false);
    expect(delta.carried).toBe(4);
    expect(delta.added.map(m => m.index)).toEqual([4, 5]);
  });

  it('says why a prompt was rewritten: the system prompt, removed messages', () => {
    const compacted = conversation(
      [
        ['user', 'Fix the parser'],
        ['user', 'Summary of the earlier work'],
      ],
      'You are the agent. (compacted)',
    );
    const delta = turnDelta(
      detail(summary('a', 1, 't-main'), grown),
      detail(summary('b', 3, 't-main'), compacted),
    );
    expect(delta.rewritten).toBe(true);
    expect(delta.changed).toEqual(['system', 'messages']);
    expect(delta.removed).toBe(5);
    expect(delta.added.map(m => m.index)).toEqual([1]);
    expect(rewriteReason(delta)).toBe(
      'system prompt changed, 5 earlier messages changed or removed',
    );
  });

  it("uses the server's promptDelta when the summary carries it", () => {
    const s = summary('b', 3, 't-main', {
      promptDelta: {
        previousId: 'a',
        addedFromMessage: 4,
        changedPrefix: true,
        changed: ['tools'],
      },
    });
    const delta = turnDelta(undefined, detail(s, grown));
    expect(delta).toMatchObject({
      previousId: 'a',
      carried: 4,
      rewritten: true,
      changed: ['tools'],
      removed: 0,
    });
    expect(delta.added.map(m => m.message.blocks[0]!.text)).toEqual([
      'edited',
      '<system-reminder>todo</system-reminder>',
    ]);
  });

  it("is the whole history for a thread's first request", () => {
    const delta = turnDelta(undefined, detail(summary('a', 1, 't-main'), before));
    expect(delta.previousId).toBeUndefined();
    expect(delta.added).toHaveLength(3);
  });
});

describe('messageDiff', () => {
  it('pairs a removed and an added message of one role as changed, and diffs its lines', () => {
    const a = conversation([
      ['user', 'one'],
      ['assistant', 'two\nthree'],
      ['user', 'four'],
    ]);
    const b = conversation(
      [
        ['user', 'one'],
        ['assistant', 'two\nTHREE'],
        ['user', 'four'],
        ['user', 'five'],
      ],
      'Another system prompt',
    );
    const diff = messageDiff(a, b);
    expect(diff.entries.map(e => e.kind)).toEqual(['same', 'changed', 'same', 'added']);
    expect(diff).toMatchObject({
      added: 1,
      removed: 0,
      changed: 1,
      systemChanged: true,
      toolsChanged: false,
    });
    expect(diffSummary(diff)).toBe('+1 message, 1 changed, system changed, tools unchanged');
    expect(lineDiff('two\nthree', 'two\nTHREE')).toEqual([
      { op: 'same', text: 'two' },
      { op: 'del', text: 'three' },
      { op: 'add', text: 'THREE' },
    ]);
  });

  it('finds removals in the middle', () => {
    const a = conversation([
      ['user', 'a'],
      ['user', 'b'],
      ['assistant', 'c'],
    ]);
    const b = conversation([
      ['user', 'a'],
      ['assistant', 'c'],
    ]);
    expect(messageDiff(a, b).entries.map(e => e.kind)).toEqual(['same', 'removed', 'same']);
  });
});

describe('sseEvents', () => {
  const body = [
    'event: message_start\ndata: {"type":"message_start","message":{"id":"m"}}',
    'event: content_block_start\ndata: {"type":"content_block_start","index":0}',
    'event: ping\ndata: {"type":"ping"}',
    'event: content_block_delta\ndata: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}',
    'event: content_block_delta\ndata: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"lo"}}',
    'event: message_stop\ndata: {"type":"message_stop"}',
    '',
  ].join('\n\n');

  it('reads every event with its type, index and offset', () => {
    const events = sseEvents(body);
    expect(events.map(e => [e.n, e.type, e.index])).toEqual([
      [1, 'message_start', undefined],
      [2, 'content_block_start', 0],
      [3, 'ping', undefined],
      [4, 'content_block_delta', 0],
      [5, 'content_block_delta', 0],
      [6, 'message_stop', undefined],
    ]);
    expect(body.slice(events[3]!.offset).startsWith('event: content_block_delta')).toBe(true);
  });

  it('collapses runs of deltas and hides ping', () => {
    const rows = collapseSseEvents(sseEvents(body));
    expect(rows.map(e => [e.type, e.count, e.text])).toEqual([
      ['message_start', 1, undefined],
      ['content_block_start', 1, undefined],
      ['content_block_delta', 2, 'Hello'],
      ['message_stop', 1, undefined],
    ]);
    expect(collapseSseEvents(sseEvents(body), true).some(e => e.type === 'ping')).toBe(true);
  });

  it('is empty for a JSON body', () => {
    expect(sseEvents('{"id":"x"}').every(e => e.type === 'message')).toBe(true);
  });
});

describe('the list: rows, totals, sorting, columns', () => {
  const exchanges = [
    summary('m1', 1, 't-main', { toolCalls: [{ id: 't1', name: 'Task' }] }),
    summary('s1', 2, 't-sub', {
      state: 'error',
      status: 529,
      usage: { inputTokens: 10 },
      costUsd: undefined,
    }),
    summary('m2', 3, 't-main', {
      toolResults: 1,
      usage: {
        inputTokens: 5_000,
        cacheReadTokens: 1000,
        cacheWriteTokens: 6000,
        outputTokens: 80,
      },
      stopReason: 'max_tokens',
      respondedAtMs: T0 + 3000 + 6000,
      durationMs: 7000,
      endedAtMs: T0 + 3000 + 7000,
    }),
    summary('tel', 5, 'other', {
      inference: false,
      api: 'other',
      usage: undefined,
      costUsd: undefined,
    }),
  ];
  const rows = trafficRows(exchanges, THREADS);

  it("links each row to its thread's neighbours, with the prompt growth and badges", () => {
    const m2 = rows.find(r => r.summary.id === 'm2')!;
    expect(m2.previousId).toBe('m1');
    expect(m2.growth).toBe(12_000 - 10_000);
    expect(m2.badges).toEqual(['slow-first-byte', 'max-tokens', 'cache-miss']);
    expect(relatedRows(rows, 'm1')).toEqual(new Map([['m2', 'results']]));
    expect(relatedRows(rows, 'm2')).toEqual(new Map([['m1', 'calls']]));
  });

  it('totals the visible rows: a filter is an aggregation', () => {
    const visible = rows.filter(row => row.summary.inference);
    const totals = visibleTotals(visible, 3);
    expect(totals).toMatchObject({
      shown: 3,
      of: 3,
      prompt: 10_000 + 10 + 12_000,
      out: 130,
      unpriced: true,
    });
    expect(totals.cost).toBeCloseTo(0.02);
    expect(totals.callMs).toBe(900 + 900 + 7000);
    expect(totalsLine(totals)).toBe(
      '3 of 3 · 22.0k prompt (45% cached) · 130 out · $0.020+ · 8.8s in calls',
    );
  });

  it('sorts by a column, numbers biggest first', () => {
    const sort = nextSort({ column: 'time', direction: 'asc' }, 'prompt');
    expect(sort).toEqual({ column: 'prompt', direction: 'desc' });
    expect(sortRows(rows, sort).map(r => r.summary.id)).toEqual(['m2', 'm1', 's1', 'tel']);
    expect(nextSort(sort, 'prompt').direction).toBe('asc');
  });

  it('drops the low-priority columns first as the container narrows', () => {
    expect(visibleColumns(1100, 2)).toEqual([
      'lane',
      'seq',
      'time',
      'thread',
      'model',
      'status',
      'prompt',
      'delta',
      'out',
      'cost',
      'dur',
      'summary',
    ]);
    const narrow = visibleColumns(420, 2);
    expect(narrow.slice(0, 6)).toEqual(['lane', 'seq', 'time', 'thread', 'model', 'status']);
    expect(narrow).not.toContain('summary');
    expect(narrow).not.toContain('dur');
    expect(visibleColumns(1100, 2, new Set(['cost']))).not.toContain('cost');
  });
});

describe('the traffic filter spec', () => {
  const rows = trafficRows(
    [
      summary('m1', 1, 't-main', { toolCalls: [{ id: 't1', name: 'Bash' }] }),
      summary('s1', 2, 't-sub', { state: 'error', status: 529, model: 'claude-haiku-4-5' }),
      summary('m2', 3, 't-main', {
        usage: { inputTokens: 200_000, outputTokens: 10 },
        durationMs: 12_000,
        costUsd: 0.2,
      }),
      summary('tel', 5, 'other', { inference: false, api: 'other' }),
    ],
    THREADS,
  );
  const ids = (q: string) =>
    rows.filter(row => rowMatches(row, parseTrafficQuery(q), null)).map(r => r.summary.id);

  it('maps # to the thread, @ to the model and ! to the state', () => {
    expect(trafficFilterSpec.sigils).toEqual({ '#': 'thread', '@': 'model', '!': 'state' });
    expect(ids('#main')).toEqual(['m1', 'm2']);
    expect(ids('#sub-agent')).toEqual(['s1']);
    expect(ids('@haiku')).toEqual(['s1']);
    expect(ids('!error')).toEqual(['s1']);
    expect(ids('-#main')).toEqual(['s1']);
  });

  it('filters by tool, status class, and numeric comparisons', () => {
    expect(ids('tool:Bash')).toEqual(['m1']);
    expect(ids('status:5xx')).toEqual(['s1']);
    expect(ids('prompt:>100k')).toEqual(['m2']);
    expect(ids('dur:>10s')).toEqual(['m2']);
    expect(ids('cost:>0.05')).toEqual(['m2']);
    expect(ids('-tool:Bash prompt:<100k')).toEqual(['s1']);
  });

  it('hides non-inference traffic unless the query names it', () => {
    expect(ids('')).toEqual(['m1', 's1', 'm2']);
    expect(ids('kind:other')).toEqual(['tel']);
    expect(ids('kind:inference,other')).toEqual(['m1', 's1', 'm2', 'tel']);
  });

  it('toggles a quick chip term and cycles the thread', () => {
    expect(toggleTerm('#main', '!error')).toBe('#main !error');
    expect(toggleTerm('#main !error', '!error')).toBe('#main');
    expect(hasTerm('#main !error', '!error')).toBe(true);
    expect(hasTerm('#main', '!error')).toBe(false);
    // A list that names the chip's value holds it; off drops just that value.
    expect(hasTerm('!error,partial', '!error')).toBe(true);
    expect(toggleTerm('#main !error,partial', '!error')).toBe('#main !partial');
    expect(hasTerm('!partial', '!error')).toBe(false);
    expect(cycleThread('', THREADS)).toBe('thread:main');
    expect(cycleThread('thread:main', THREADS)).toBe('thread:sub-agent-1');
    expect(cycleThread('!error thread:sub-agent-1', THREADS)).toBe('!error');
  });

  it('refuses a bad comparison, and an unknown key', () => {
    expect(parseTrafficQuery('prompt:lots').errors[0]!.message).toBe(
      'prompt: takes a comparison such as prompt:>100k',
    );
    expect(parseTrafficQuery('account:x').errors[0]!.code).toBe('unknown_key');
  });
});
