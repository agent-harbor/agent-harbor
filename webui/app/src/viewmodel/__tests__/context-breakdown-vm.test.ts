/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Context breakdown ViewModel tests (WPAR-AREQ2 of specs/WebUI-PRD.md; SVSB-AREQ3,
 * § Context breakdown of specs/Session-Viewer-Status-Bar.md; milestone M12b of the
 * status-row plan).
 *
 * The answer is the literal the Rust tests give the endpoint
 * (`crates/ah-tui/tests/context_breakdown_endpoint.rs`, `answer`): `src/foo.rs`
 * read at lines 1-200 and 410-460, a memory file with unknown lines, a long path
 * whose range list the holder cut, the four parts with an MCP tool set, the
 * largest results, a cache of 5 minutes with 184.9 s left and a cost if cold of
 * 79,240 micro-dollars. Every asserted text below is a literal written here, not
 * computed from the fixture.
 *
 * Mocks, justified. The ViewModel's services are a stub: the endpoint (the real
 * route, its holder and its tokenizers) is covered by the Rust suites
 * (`context_breakdown_hub`, `context_breakdown_endpoint`) and the rest-client
 * mirrors of its types by `js-libs/rest-client/tests/context-breakdown.test.ts`
 * against openapi.json; what is tested here is what the ViewModel does with an
 * answer, a refusal and a later request. The stub counts every ask the ViewModel
 * makes and records its query, which is how "a completing main request asks
 * nothing" and "reopening asks nothing" are asserted; it answers when the test
 * says so, to hold the `counting...` state open. The clock is a stub too, so the
 * time left counts down without waiting. Nothing else is replaced: the
 * ViewModel and its formatting run for real.
 *
 * Vacuity guards: every ask count is asserted to be non-zero before it is
 * asserted not to grow, and each state's rows are non-empty literals.
 */

import { describe, expect, it } from 'vitest';
import {
  ApiClientError,
  type ContextBreakdown,
  type ContextBreakdownQuery,
} from '@agent-harbor/rest-client';
import {
  ContextBreakdownVM,
  KEPT_ENTRIES,
  formatBreakdownCount,
  formatColdCost,
  formatDuration,
  formatRanges,
} from '@agent-harbor/webui-shared/viewmodel/context-breakdown-vm';

function answer(requestId: string, estimated: boolean, sessionId = 'ses-1'): ContextBreakdown {
  const part = (kind: 'system' | 'tools' | 'memory' | 'messages', tokens: number) => ({
    kind,
    tokens,
    estimated,
  });
  return {
    sessionId,
    requestId,
    model: 'claude-opus-5-5',
    answeredAtMs: 1_762_500_123_456,
    computedAtMs: 1_762_500_101_000,
    window: { tokens: 200_000, source: 'catalog' },
    prompt: { tokens: 21_057 },
    output: { tokens: 287 },
    counting: {
      method: estimated ? 'claude-legacy-bpe' : 'tiktoken',
      estimated,
      reason: estimated ? 'proportional' : 'ok',
      scale: 0.97,
    },
    parts: [
      part('system', 3_120),
      part('tools', 9_410),
      part('memory', 1_850),
      part('messages', 6_677),
    ],
    toolSets: [
      { label: 'built-in', tokens: 7_010, tools: 17 },
      { label: 'mcp__playwright', tokens: 2_400, tools: 21 },
    ],
    files: [
      {
        path: 'src/foo.rs',
        tokens: 3_100,
        ranges: [
          { start: 1, end: 200 },
          { start: 410, end: 460 },
        ],
        rangesTruncated: false,
        access: ['read', 'edit'],
        calls: 3,
        estimated,
      },
      {
        path: 'CLAUDE.md',
        tokens: 1_850,
        ranges: null,
        rangesTruncated: false,
        access: ['memory'],
        calls: 1,
        estimated,
      },
      {
        path: '/very/long/directory/of/the/workspace/crates/ah-tui/src/view_model/context_breakdown.rs',
        tokens: 842,
        ranges: [
          { start: 7, end: 7 },
          { start: 20, end: 31 },
        ],
        rangesTruncated: true,
        access: ['read'],
        calls: 2,
        estimated,
      },
    ],
    filesOmitted: { count: 0, tokens: 0 },
    otherToolResults: { tokens: 840, count: 6 },
    largestItems: [
      { kind: 'toolResult', tool: 'Bash', turn: 14, tokens: 1_900, estimated },
      { kind: 'attachment', mediaType: 'image/png', turn: 3, tokens: 1_250, estimated: true },
    ],
    cache: {
      readTokens: 21_054,
      write5mTokens: 0,
      write1hTokens: 0,
      writeDefaultTokens: 0,
      uncachedTokens: 3,
      lifetime: '5m',
      expiresInMs: 184_900,
      expired: false,
    },
    costIfColdMicroUsd: 79_240,
    priceBasis: { tableVersion: '2026-11-05', model: 'claude-opus-5-5' },
  };
}

/** A stub endpoint that holds each ask open until the test settles it. */
class StubEndpoint {
  readonly calls: Array<{ sessionId: string; query: ContextBreakdownQuery }> = [];
  private readonly pending: Array<{
    resolve: (value: ContextBreakdown) => void;
    reject: (error: unknown) => void;
  }> = [];
  clock = 1_000_000;

  readonly services = {
    fetchBreakdown: (sessionId: string, query: ContextBreakdownQuery) => {
      this.calls.push({ sessionId, query: { ...query } });
      return new Promise<ContextBreakdown>((resolve, reject) => {
        this.pending.push({ resolve, reject });
      });
    },
    now: () => this.clock,
  };

  /** Answers the oldest open ask. */
  async answer(value: ContextBreakdown): Promise<void> {
    this.pending.shift()!.resolve(value);
    await Promise.resolve();
    await Promise.resolve();
  }

  /** Refuses the oldest open ask. */
  async refuse(error: unknown): Promise<void> {
    this.pending.shift()!.reject(error);
    await Promise.resolve();
    await Promise.resolve();
  }
}

function refusal(status: number, body: Record<string, unknown>): ApiClientError {
  return new ApiClientError('refused', status, {
    type: 'about:blank',
    title: 'Context Breakdown Unavailable',
    status,
    detail: 'd',
    ...body,
  } as never);
}

function setup(latest: string | null = 'req_main-1') {
  const endpoint = new StubEndpoint();
  const vm = new ContextBreakdownVM(endpoint.services);
  vm.setSession('ses-1');
  vm.setLatestRequestId(latest);
  return { endpoint, vm };
}

describe('the popup asks when it opens and shows counting... until the answer', () => {
  it('asks nothing before a main request completed, and nothing by itself after', () => {
    const { endpoint, vm } = setup(null);
    expect(vm.view().status).toBe('idle');
    vm.open();
    expect(endpoint.calls).toHaveLength(0);
    expect(vm.view()).toMatchObject({ status: 'idle', files: [], parts: [], canRefresh: false });
    // A request completing without the popup ever opening asks nothing either.
    vm.setLatestRequestId('req_main-1');
    expect(endpoint.calls).toHaveLength(0);
    expect(vm.view().status).toBe('idle');
  });

  it('shows counting... while the ask is open, then the files first, parts, results and cache', async () => {
    const { endpoint, vm } = setup();
    vm.open();
    expect(endpoint.calls).toEqual([{ sessionId: 'ses-1', query: { requestId: 'req_main-1' } }]);
    expect(vm.view()).toMatchObject({
      status: 'loading',
      loadingNote: 'counting...',
      files: [],
      parts: [],
      canRefresh: false,
    });

    await endpoint.answer(answer('req_main-1', false));
    const view = vm.view();
    expect(view.status).toBe('ready');
    expect(view.loadingNote).toBeNull();
    expect(view.staleNote).toBeNull();
    expect(view.files).toEqual([
      { label: 'src/foo.rs 1-200, 410-460', value: '3.1K' },
      { label: 'CLAUDE.md', value: '1.9K' },
      {
        label:
          '/very/long/directory/of/the/workspace/crates/ah-tui/src/view_model/context_breakdown.rs 7, 20-31, ...',
        value: '842',
      },
    ]);
    expect(view.filesNote).toBeNull();
    expect(view.filesOmitted).toBeNull();
    expect(view.parts).toEqual([
      { label: 'System prompt', value: '3.1K' },
      { label: 'Tool definitions', value: '9.4K' },
      { label: 'built-in (17)', value: '7.0K', indent: true },
      { label: 'mcp__playwright (21)', value: '2.4K', indent: true },
      { label: 'Memory files', value: '1.9K' },
      { label: 'Messages', value: '6.7K' },
    ]);
    expect(view.largest).toEqual([
      { label: 'Bash result, turn 14', value: '1.9K' },
      { label: 'image/png, turn 3', value: '~1.3K' },
      { label: 'Other tool results (6)', value: '840' },
    ]);
    expect(view.cache).toEqual([
      { label: 'Lifetime', value: '5 minutes' },
      { label: 'Expires in', value: '3:04' },
      { label: 'Cost if cold', value: '$0.0792' },
    ]);
    // Exact counts: no `~` on a file, a part or the footnote.
    expect(view.footnote).toBeNull();
    expect(view.canRefresh).toBe(true);
    expect(view.ticking).toBe(true);
  });

  it('keeps the answer per (session, requestId): a second open asks nothing', async () => {
    const { endpoint, vm } = setup();
    vm.open();
    await endpoint.answer(answer('req_main-1', false));
    const before = vm.view();
    vm.open();
    vm.open();
    expect(endpoint.calls).toHaveLength(1);
    expect(vm.asks).toBe(1);
    expect(vm.view()).toEqual(before);
    // An ask that is still being counted is not asked again either.
    const second = setup();
    second.vm.open();
    second.vm.open();
    expect(second.endpoint.calls).toHaveLength(1);
  });

  it('keeps an answer across a switch to another session and back', async () => {
    const { endpoint, vm } = setup();
    vm.open();
    await endpoint.answer(answer('req_main-1', false));
    vm.setSession('ses-2');
    expect(vm.view().status).toBe('idle');
    vm.setSession('ses-1');
    vm.setLatestRequestId('req_main-1');
    vm.open();
    expect(endpoint.calls).toHaveLength(1);
    expect(vm.view().status).toBe('ready');
    expect(vm.view().files[0]).toEqual({ label: 'src/foo.rs 1-200, 410-460', value: '3.1K' });
  });

  it('drops an answer that arrives after the session changed', async () => {
    const { endpoint, vm } = setup();
    vm.open();
    vm.setSession('ses-2');
    await endpoint.answer(answer('req_main-1', false));
    expect(vm.view().status).toBe('idle');
    expect(vm.view().files).toEqual([]);
  });

  it('bounds the answers it keeps', async () => {
    const { endpoint, vm } = setup('req_0');
    for (let index = 0; index < KEPT_ENTRIES + 3; index += 1) {
      vm.setLatestRequestId(`req_${index}`);
      vm.open();
      await endpoint.answer(answer(`req_${index}`, false));
    }
    expect(endpoint.calls).toHaveLength(KEPT_ENTRIES + 3);
    // The oldest was forgotten: opening for it asks again. The newest is kept.
    vm.setLatestRequestId('req_0');
    vm.open();
    expect(endpoint.calls).toHaveLength(KEPT_ENTRIES + 4);
    vm.setLatestRequestId(`req_${KEPT_ENTRIES + 2}`);
    vm.open();
    expect(endpoint.calls).toHaveLength(KEPT_ENTRIES + 4);
  });
});

describe('a later main request marks the answer stale and never asks', () => {
  it('leaves the ask count at 1 when a main request completes (negative control)', async () => {
    const { endpoint, vm } = setup();
    vm.open();
    await endpoint.answer(answer('req_main-1', false));
    expect(vm.asks).toBe(1);

    vm.setLatestRequestId('req_main-2');
    vm.setLatestRequestId('req_main-3');
    vm.tick();
    expect(vm.asks).toBe(1);
    expect(endpoint.calls).toHaveLength(1);
    const view = vm.view();
    expect(view.status).toBe('ready');
    expect(view.staleNote).toBe('stale: a newer request finished; press Refresh');
    // The old rows stay on screen, and Refresh is offered.
    expect(view.files[0]).toEqual({ label: 'src/foo.rs 1-200, 410-460', value: '3.1K' });
    expect(view.canRefresh).toBe(true);
  });

  it('asks again on Refresh, for the latest request, and shows counting... over the stale rows', async () => {
    const { endpoint, vm } = setup();
    vm.open();
    await endpoint.answer(answer('req_main-1', false));
    vm.setLatestRequestId('req_main-2');

    vm.refresh();
    expect(endpoint.calls).toHaveLength(2);
    expect(endpoint.calls[1]).toEqual({ sessionId: 'ses-1', query: { requestId: 'req_main-2' } });
    const counting = vm.view();
    expect(counting.loadingNote).toBe('counting...');
    expect(counting.staleNote).toBe('stale: a newer request finished; press Refresh');
    expect(counting.canRefresh).toBe(false);
    expect(counting.files.length).toBeGreaterThan(0);

    await endpoint.answer(answer('req_main-2', false));
    const fresh = vm.view();
    expect(fresh.staleNote).toBeNull();
    expect(fresh.loadingNote).toBeNull();
    // Opening the popup again for the same request asks nothing more.
    vm.open();
    expect(endpoint.calls).toHaveLength(2);
  });

  it('asks the holder to recompute when Refresh is pressed on an answer already kept', async () => {
    const { endpoint, vm } = setup();
    vm.open();
    await endpoint.answer(answer('req_main-1', false));
    vm.refresh();
    expect(endpoint.calls[1]).toEqual({
      sessionId: 'ses-1',
      query: { requestId: 'req_main-1', refresh: true },
    });
    // Not while one is being counted.
    vm.refresh();
    expect(endpoint.calls).toHaveLength(2);
  });
});

describe('estimated counts', () => {
  it('shows ~ on each estimated count and a footnote, and none on exact counts', async () => {
    const { endpoint, vm } = setup();
    vm.open();
    await endpoint.answer(answer('req_main-1', true));
    const view = vm.view();
    expect(view.files[0]).toEqual({ label: 'src/foo.rs 1-200, 410-460', value: '~3.1K' });
    expect(view.parts[0]).toEqual({ label: 'System prompt', value: '~3.1K' });
    expect(view.parts[2]).toEqual({ label: 'built-in (17)', value: '~7.0K', indent: true });
    expect(view.largest[0]).toEqual({ label: 'Bash result, turn 14', value: '~1.9K' });
    expect(view.largest[2]).toEqual({ label: 'Other tool results (6)', value: '~840' });
    expect(view.footnote).toBe(
      "~ estimated: each count is the legacy Claude tokenizer's share of the provider's total",
    );
    expect(formatBreakdownCount(842, false)).toBe('842');
    expect(formatBreakdownCount(842, true)).toBe('~842');
    expect(formatBreakdownCount(1_250_000, false)).toBe('1.3M');
  });
});

describe('the time left', () => {
  it('counts down against the clock from the answer, shows expired at zero and stops ticking', async () => {
    const { endpoint, vm } = setup();
    vm.open();
    await endpoint.answer(answer('req_main-1', false));
    expect(vm.view().cache[1]).toEqual({ label: 'Expires in', value: '3:04' });

    endpoint.clock += 60_000;
    vm.tick();
    expect(vm.view().cache[1]).toEqual({ label: 'Expires in', value: '2:04' });
    expect(vm.view().ticking).toBe(true);

    endpoint.clock += 200_000;
    expect(vm.view().cache[1]).toEqual({ label: 'Expires in', value: 'expired' });
    expect(vm.view().ticking).toBe(false);
    // The clock asks nothing.
    expect(vm.asks).toBe(1);
  });

  it('words a lifetime and omits a cost the answer does not carry', async () => {
    const { endpoint, vm } = setup();
    vm.open();
    const unpriced = answer('req_main-1', false);
    unpriced.cache = { ...unpriced.cache, lifetime: 'unknown', expired: false };
    delete unpriced.cache.expiresInMs;
    delete unpriced.costIfColdMicroUsd;
    await endpoint.answer(unpriced);
    expect(vm.view().cache).toEqual([{ label: 'Lifetime', value: 'unknown' }]);
    expect(vm.view().ticking).toBe(false);
  });
});

describe('the cost of the next request after an account switch (M12c)', () => {
  // The four forms of SVSB § Account popup, "The confirmation": the TUI's `SwitchCost::from_endpoint`.
  it('is unknown until the breakdown is asked for, counting while it is counted, then the cost if cold', async () => {
    const { endpoint, vm } = setup();
    expect(vm.coldCost()).toEqual({ kind: 'unknown' });
    vm.open();
    expect(vm.coldCost()).toEqual({ kind: 'counting' });
    await endpoint.answer(answer('req_main-1', false));
    expect(vm.coldCost()).toEqual({ kind: 'warm', microUsd: 79_240 });
  });

  it('is unknown when the breakdown is refused or serves no cost, and before any request completed', async () => {
    const refused = setup();
    refused.vm.open();
    await refused.endpoint.refuse(refusal(503, { code: 'holder_unreachable' }));
    expect(refused.vm.coldCost()).toEqual({ kind: 'unknown' });

    const free = setup();
    free.vm.open();
    const unpriced = answer('req_main-1', false);
    delete unpriced.costIfColdMicroUsd;
    await free.endpoint.answer(unpriced);
    expect(free.vm.coldCost()).toEqual({ kind: 'unknown' });

    expect(setup(null).vm.coldCost()).toEqual({ kind: 'unknown' });
  });

  it('is expired when the cache flag says so, or once its time left is counted down, even with a cost', async () => {
    const flagged = setup();
    flagged.vm.open();
    const gone = answer('req_main-1', false);
    // The flag alone: the time left it carries is still positive, so only the flag says expired.
    gone.cache = { ...gone.cache, expired: true, expiresInMs: 184_900 };
    await flagged.endpoint.answer(gone);
    expect(gone.costIfColdMicroUsd).toBe(79_240);
    expect(flagged.vm.coldCost()).toEqual({ kind: 'expired' });

    // 184.9 s left at the answer: warm at 184 s, expired from 185 s on the viewer's clock.
    const { endpoint, vm } = setup();
    vm.open();
    await endpoint.answer(answer('req_main-1', false));
    endpoint.clock += 184_000;
    expect(vm.coldCost()).toEqual({ kind: 'warm', microUsd: 79_240 });
    endpoint.clock += 1_000;
    expect(vm.coldCost()).toEqual({ kind: 'expired' });
    // The clock asks nothing.
    expect(vm.asks).toBe(1);
  });

  it('prices an answer that describes an earlier request, and counts again while a newer one is asked', async () => {
    const { endpoint, vm } = setup();
    vm.open();
    await endpoint.answer(answer('req_main-1', false));
    vm.setLatestRequestId('req_main-2');
    // Stale, nothing asked for the new request: the cached prefix it priced is still the holder's.
    expect(vm.coldCost()).toEqual({ kind: 'warm', microUsd: 79_240 });
    vm.refresh();
    expect(vm.coldCost()).toEqual({ kind: 'counting' });
  });
});

describe('each refusal is shown in words, in place of the rows', () => {
  const cases: Array<[string, ApiClientError | Error, string]> = [
    [
      '409 after a newer request',
      refusal(409, { code: 'request_superseded', latestRequestId: 'req_main-9' }),
      'a newer request finished; press Refresh',
    ],
    [
      '503 holder unreachable',
      refusal(503, { code: 'holder_unreachable' }),
      'the proxy did not answer',
    ],
    [
      '410 ended session',
      refusal(410, { code: 'body_unavailable', reason: 'session_ended' }),
      'the session has ended, so its request is no longer held',
    ],
    [
      '410 evicted',
      refusal(410, { code: 'body_unavailable', reason: 'evicted' }),
      'the request is no longer held',
    ],
    [
      '410 never captured',
      refusal(410, { code: 'body_unavailable', reason: 'not_captured' }),
      'no request of this session was captured here',
    ],
    ['404 session not found', refusal(404, { code: 'session_not_found' }), 'not available'],
    ['401 sign-in', refusal(401, {}), 'not available'],
    [
      '429 with a wait',
      refusal(429, { code: 'too_many_requests', retryAfterSeconds: 42 }),
      'too many requests, try again in 42s',
    ],
    ['no answer at all', new TypeError('Failed to fetch'), 'the proxy did not answer'],
  ];

  it.each(cases)('%s', async (_name, error, words) => {
    const { endpoint, vm } = setup();
    vm.open();
    await endpoint.refuse(error);
    const view = vm.view();
    expect(view).toMatchObject({
      status: 'failed',
      errorWords: words,
      files: [],
      parts: [],
      loadingNote: null,
      canRefresh: true,
    });
    expect(words.length).toBeGreaterThan(0);
  });

  it('asks the holder for the request it keeps after a 409, and never by itself', async () => {
    const { endpoint, vm } = setup();
    vm.open();
    await endpoint.refuse(
      refusal(409, { code: 'request_superseded', latestRequestId: 'req_main-9' }),
    );
    expect(endpoint.calls).toHaveLength(1);

    vm.refresh();
    expect(endpoint.calls).toHaveLength(2);
    expect(endpoint.calls[1]).toEqual({ sessionId: 'ses-1', query: {} });
    await endpoint.answer(answer('req_main-9', false));
    // The answer describes the request the holder keeps; the popup follows it.
    expect(vm.view().status).toBe('ready');
  });

  it('asks again when the popup is reopened after a refusal', async () => {
    const { endpoint, vm } = setup();
    vm.open();
    await endpoint.refuse(refusal(503, { code: 'holder_unreachable' }));
    vm.open();
    expect(endpoint.calls).toHaveLength(2);
    await endpoint.answer(answer('req_main-1', false));
    expect(vm.view().status).toBe('ready');
  });
});

describe('formats', () => {
  it('words ranges, durations and the cost if cold', () => {
    expect(
      formatRanges(
        [
          { start: 1, end: 200 },
          { start: 410, end: 460 },
        ],
        false,
      ),
    ).toBe('1-200, 410-460');
    expect(formatRanges([{ start: 7, end: 7 }], true)).toBe('7, ...');
    expect(formatRanges(null, false)).toBe('');
    expect(formatDuration(184_900)).toBe('3:04');
    expect(formatDuration(3_723_000)).toBe('1:02:03');
    expect(formatDuration(-5)).toBe('0:00');
    expect(formatColdCost(79_240)).toBe('$0.0792');
    expect(formatColdCost(12_340_000)).toBe('$12.34');
  });
});
