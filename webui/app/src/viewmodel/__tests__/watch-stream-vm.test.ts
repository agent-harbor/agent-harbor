/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session watch streams in the WebUI (REST-Service/API.md § Session watch streams;
 * WebUI-PRD.md WDASH-AREQ1; milestone M12a): the protocol decision, the page's
 * stream cap, a card's stream lifecycle, the compact cost chip and the detail
 * adapter of the status row.
 *
 * Mocks, justified. Three things a Node test cannot produce are stubbed, and each
 * stub is the smallest one that lets the real code run:
 * - the stream service (`openWatch`) records its handlers instead of opening an
 *   EventSource; the server's frames are the handlers' input, so the frame handling
 *   and the lifecycle run for real. The real EventSource wiring is covered by
 *   js-libs/rest-client/tests/usage-summary.test.ts and by the Playwright spec
 *   status-row-parity-cost-context against the mock server;
 * - the Resource Timing lookup (`readNextHop`) returns the `nextHopProtocol` a
 *   browser would report, because Node has no Resource Timing for a stream. The
 *   decision that reads it (`watchTransportFor`, `nextHopProtocolOf`, the gate) is
 *   real;
 * - the figures are the literals of the fixture the Rust tests assert
 *   (`webui/shared/src/viewmodel/__fixtures__/usage-summary.ts`); nothing is computed
 *   by the test.
 * The stream cap is the real limiter, not a stub.
 *
 * Vacuity guards: every probe and open count is asserted non-zero before it is
 * asserted unchanged; every chip text is a literal.
 */

import { describe, expect, it } from 'vitest';
import type {
  SessionListCost,
  SessionWatchLevel,
  SessionWatchHandlers,
} from '@agent-harbor/rest-client';
import { replayedSessionSummary } from '@agent-harbor/webui-shared/viewmodel/__fixtures__/usage-summary';
import {
  SessionCardWatchVM,
  WATCH_MAX_STREAMS_PER_PAGE,
  WatchTransportGate,
  cardCostFigure,
  compactCostChip,
  createWatchStreamLimiter,
  detailWatchHandlers,
  listNextHopProtocolOf,
  watchTransportFor,
  type CardWatchServices,
} from '@agent-harbor/webui-shared/viewmodel/watch-stream-vm';
import { API_EQUIVALENT_TOOLTIP } from '@agent-harbor/webui-shared/viewmodel/cost-figures';

const URL_OF = (sessionId: string, level: SessionWatchLevel) =>
  `https://hub.test/api/v1/sessions/${sessionId}/watch?level=${level}`;

const COST: SessionListCost = {
  apiEquivalentMicroUsd: 608_200,
  realMicroUsd: 410_000,
  realApproximate: true,
};

/** A recording stream service: each open is a stream the test drives. */
function watchStub() {
  const opened: Array<{
    sessionId: string;
    level: SessionWatchLevel;
    handlers: SessionWatchHandlers;
  }> = [];
  let closes = 0;
  const services: CardWatchServices = {
    openWatch: (sessionId, level, handlers) => {
      opened.push({ sessionId, level, handlers });
      return () => {
        closes += 1;
      };
    },
    watchUrl: URL_OF,
  };
  return {
    services,
    opened,
    closes: () => closes,
    last: () => opened[opened.length - 1]!,
  };
}

describe('the protocol decision (REST-Service/API.md § Deployment: TLS and HTTP/2)', () => {
  it.each([
    ['h2', 'streams'],
    ['http/1.1', 'fallback'],
    ['h3', 'fallback'],
    ['', 'fallback'],
    [undefined, 'fallback'],
    [null, 'fallback'],
  ] as const)('nextHopProtocol %p is the %s transport', (protocol, transport) => {
    expect(watchTransportFor(protocol)).toBe(transport);
  });

  it('reads the most recent session-list entry for this origin, and none when the browser has none yet', () => {
    const origin = 'https://hub.test';
    expect(
      listNextHopProtocolOf(
        [
          { name: `${origin}/api/v1/sessions?perPage=50`, nextHopProtocol: 'http/1.1' },
          { name: `${origin}/api/v1/tasks`, nextHopProtocol: 'http/1.1' },
          { name: `${origin}/api/v1/sessions?perPage=50`, nextHopProtocol: 'h2' },
        ],
        origin,
      ),
    ).toBe('h2');
    // Another path, and a session's own path, are not the list.
    expect(
      listNextHopProtocolOf(
        [
          { name: `${origin}/api/v1/sessions/ses-1/watch?level=card`, nextHopProtocol: 'h2' },
          { name: `${origin}/api/v1/sessionsX`, nextHopProtocol: 'h2' },
        ],
        origin,
      ),
    ).toBeUndefined();
    // Another origin's list is not this page's.
    expect(
      listNextHopProtocolOf(
        [{ name: 'https://other.test/api/v1/sessions', nextHopProtocol: 'h2' }],
        origin,
      ),
    ).toBeUndefined();
    expect(listNextHopProtocolOf([], origin)).toBeUndefined();
  });

  it('a list entry with no protocol (a cross-origin response) is the fallback', () => {
    expect(
      listNextHopProtocolOf(
        [{ name: 'https://hub.test/api/v1/sessions', nextHopProtocol: '' }],
        'https://hub.test',
      ),
    ).toBe('');
    expect(watchTransportFor('')).toBe('fallback');
  });

  it('the list entry says h2: the gate opens the per-card streams (the decision is kept)', () => {
    let entry: string | undefined;
    const gate = new WatchTransportGate(() => entry);
    expect(gate.transport).toBe('fallback');
    expect(gate.mayOpen()).toBe(false); // no list entry yet: no card streams
    entry = 'h2';
    expect(gate.mayOpen()).toBe(true);
    expect(gate.mayOpen()).toBe(true);
    expect(gate.transport).toBe('streams');
    entry = 'http/1.1'; // a later entry does not change a decision already made
    expect(gate.mayOpen()).toBe(true);
  });

  it('a list entry that says HTTP/1.1 or nothing keeps every card on the fallback', () => {
    const http11 = new WatchTransportGate(() => 'http/1.1');
    expect(http11.mayOpen()).toBe(false);
    expect(http11.transport).toBe('fallback');
    const empty = new WatchTransportGate(() => '');
    expect(empty.mayOpen()).toBe(false);
    expect(empty.transport).toBe('fallback');
  });

  it('a page whose list entry never appears (no request in this browser) streams nothing', () => {
    const gate = new WatchTransportGate(() => undefined);
    expect(gate.mayOpen()).toBe(false);
    expect(gate.mayOpen()).toBe(false);
    expect(gate.transport).toBe('fallback');
  });
});

describe('the page cap of 64 concurrent streams', () => {
  it('is 64, and grants up to the cap and no more', () => {
    expect(WATCH_MAX_STREAMS_PER_PAGE).toBe(64);
    const limiter = createWatchStreamLimiter();
    const releases = Array.from({ length: 64 }, () => limiter.acquire());
    expect(releases.every(release => release !== null)).toBe(true);
    expect(limiter.acquire()).toBeNull();
    expect(limiter.active()).toBe(64);
    releases[0]!();
    expect(limiter.active()).toBe(63);
    expect(limiter.acquire()).not.toBeNull();
  });

  it('a release given back twice frees one slot only', () => {
    const limiter = createWatchStreamLimiter(2);
    const first = limiter.acquire()!;
    limiter.acquire();
    first();
    first();
    expect(limiter.active()).toBe(1);
  });
});

describe('a card stream (WDASH-AREQ1: open while visible, closed when hidden or unmounted)', () => {
  /** A VM on a page that has already decided the transport. */
  function vmOn(transport: 'h2' | 'http/1.1', limiter = createWatchStreamLimiter()) {
    const stub = watchStub();
    const gate = new WatchTransportGate(() => transport);
    const vm = new SessionCardWatchVM('ses-1', stub.services, gate, limiter);
    return { vm, stub, gate, limiter };
  }

  it('opens nothing while hidden, opens once when visible, and asks for the card level', () => {
    const { vm, stub } = vmOn('h2');
    expect(stub.opened).toHaveLength(0);
    vm.setVisible(true);
    expect(stub.opened).toHaveLength(1);
    expect(stub.last()).toMatchObject({ sessionId: 'ses-1', level: 'card' });
    vm.setVisible(true);
    expect(stub.opened).toHaveLength(1);
  });

  it('closes when it goes off screen, gives its slot back, and reopens when back on screen', () => {
    const { vm, stub, limiter } = vmOn('h2');
    vm.setVisible(true);
    expect(limiter.active()).toBe(1);
    vm.setVisible(false);
    expect(stub.closes()).toBe(1);
    expect(limiter.active()).toBe(0);
    expect(vm.state.status).toBe('idle');
    vm.setVisible(true);
    expect(stub.opened).toHaveLength(2);
    expect(stub.closes()).toBe(1);
  });

  it('closes on unmount, and a later frame of the closed stream changes nothing', () => {
    const { vm, stub, limiter } = vmOn('h2');
    vm.setVisible(true);
    const handlers = stub.last().handlers;
    handlers.onSnapshot({
      sessionId: 'ses-1',
      level: 'card',
      status: 'running',
      awaitsInput: false,
    });
    expect(vm.state.card?.status).toBe('running');
    vm.dispose();
    expect(stub.closes()).toBe(1);
    expect(limiter.active()).toBe(0);
    handlers.onChange({
      sessionId: 'ses-1',
      level: 'card',
      status: 'completed',
      awaitsInput: false,
    });
    expect(vm.state.card?.status).toBe('running');
    vm.setVisible(true);
    expect(stub.opened).toHaveLength(1);
  });

  it('replaces the card object whole on each frame: a change without cost clears the chip figure', () => {
    const { vm, stub } = vmOn('h2');
    vm.setVisible(true);
    const handlers = stub.last().handlers;
    handlers.onSnapshot({
      sessionId: 'ses-1',
      level: 'card',
      status: 'running',
      awaitsInput: false,
      cost: COST,
    });
    expect(vm.state.card).toEqual({ status: 'running', awaitsInput: false, cost: COST });
    expect(vm.state.status).toBe('live');
    handlers.onChange({ sessionId: 'ses-1', level: 'card', status: 'running', awaitsInput: true });
    expect(vm.state.card).toEqual({ status: 'running', awaitsInput: true });
  });

  it('a card with no slot left stays idle and shows the list figures', () => {
    const limiter = createWatchStreamLimiter(1);
    const first = vmOn('h2', limiter);
    const second = vmOn('h2', limiter);
    first.vm.setVisible(true);
    second.vm.setVisible(true);
    expect(first.stub.opened).toHaveLength(1);
    expect(second.stub.opened).toHaveLength(0);
    expect(second.vm.state.status).toBe('idle');
  });

  it('on the HTTP/1.1 fallback no card opens a stream, however many cards are visible', () => {
    const stub = watchStub();
    const gate = new WatchTransportGate(() => 'http/1.1');
    const limiter = createWatchStreamLimiter();
    const cards = ['ses-1', 'ses-2', 'ses-3'].map(
      id => new SessionCardWatchVM(id, stub.services, gate, limiter),
    );
    for (const card of cards) card.setVisible(true);
    expect(stub.opened).toHaveLength(0);
    expect(limiter.active()).toBe(0);
    expect(gate.transport).toBe('fallback');
  });

  it('on HTTP/2 (the list entry says h2) every visible card opens its own card stream', () => {
    const stub = watchStub();
    const gate = new WatchTransportGate(() => 'h2');
    const limiter = createWatchStreamLimiter();
    const cards = ['ses-1', 'ses-2'].map(
      id => new SessionCardWatchVM(id, stub.services, gate, limiter),
    );
    for (const card of cards) card.setVisible(true);
    expect(stub.opened).toHaveLength(2);
    expect(stub.opened.every(open => open.level === 'card')).toBe(true);
    expect(gate.transport).toBe('streams');
  });

  it('a refused open (401, 404, 429 or 503) closes the card, which then shows the list figures', () => {
    const { vm, stub, limiter } = vmOn('h2');
    vm.setVisible(true);
    stub.last().handlers.onError?.(true);
    expect(vm.state.status).toBe('closed');
    expect(limiter.active()).toBe(0);
  });

  it('a broken connection the browser retries shows reconnecting, with the last card kept', () => {
    const { vm, stub } = vmOn('h2');
    vm.setVisible(true);
    stub.last().handlers.onSnapshot({
      sessionId: 'ses-1',
      level: 'card',
      status: 'running',
      awaitsInput: false,
    });
    stub.last().handlers.onError?.(false);
    expect(vm.state.status).toBe('reconnecting');
    expect(vm.state.card?.status).toBe('running');
  });
});

describe('the compact cost chip (WUI-AREQ1: the cost in subscription-equivalent dollars, WebUI-PRD.md § Where the figures come from)', () => {
  it('shows the real figure with ~ when the card says it is approximate, by default', () => {
    expect(compactCostChip(COST, true)).toEqual({
      text: '~$0.41',
      ariaLabel: 'Session cost ~$0.41',
    });
  });

  it('shows the API-equivalent figure, labelled API and with no mark, when Show real cost is off', () => {
    expect(compactCostChip(COST, false)).toEqual({
      text: '$0.61 API',
      title: API_EQUIVALENT_TOOLTIP,
      ariaLabel: 'Session cost $0.61 API (API-rate equivalent)',
    });
  });

  it('shows no ~ when realApproximate is false (negative control)', () => {
    expect(compactCostChip({ ...COST, realApproximate: false }, true)?.text).toBe('$0.41');
  });

  it('shows no chip without a cost (no usage source, or not readable)', () => {
    expect(compactCostChip(undefined, true)).toBeNull();
  });

  it('the fixture figures of the replayed session read as the Rust tests assert them', () => {
    const summary = replayedSessionSummary();
    expect(
      compactCostChip(
        {
          apiEquivalentMicroUsd: summary.cost.apiEquivalentMicroUsd,
          realMicroUsd: summary.cost.realMicroUsd,
          realApproximate: summary.cost.realApproximate,
        },
        true,
      )?.text,
    ).toBe('$0.61');
  });
});

describe('which cost a card shows', () => {
  it('the live card stream is the authority; otherwise the list item field is', () => {
    expect(
      cardCostFigure(
        { card: { status: 'running', awaitsInput: false, cost: COST }, status: 'live' },
        { cost: undefined },
      ),
    ).toEqual(COST);
    expect(
      cardCostFigure(
        { card: { status: 'running', awaitsInput: false }, status: 'live' },
        { cost: COST },
      ),
    ).toBeUndefined();
    expect(cardCostFigure({ card: null, status: 'idle' }, { cost: COST })).toEqual(COST);
  });
});

describe('the status row on a level=detail stream', () => {
  it('the snapshot replaces the summary and a change replaces the fields it names', () => {
    const summary = replayedSessionSummary();
    const got: string[] = [];
    const handlers = detailWatchHandlers({
      onSnapshot: s => got.push(`snapshot:${s.sessionId}`),
      onChange: fields => got.push(`change:${Object.keys(fields).sort().join(',')}`),
    });
    handlers.onSnapshot({
      sessionId: 'ses-usage-fixture',
      level: 'detail',
      status: 'running',
      awaitsInput: false,
      summary,
    } as never);
    handlers.onChange({
      sessionId: 'ses-usage-fixture',
      level: 'detail',
      summary: { asOfMs: 5, rate: summary.rate },
    } as never);
    expect(got).toEqual(['snapshot:ses-usage-fixture', 'change:asOfMs,rate']);
  });

  it('a card-only change carries no summary and reaches the status row not at all (negative control)', () => {
    let calls = 0;
    const handlers = detailWatchHandlers({
      onSnapshot: () => {
        calls += 1;
      },
      onChange: () => {
        calls += 1;
      },
    });
    handlers.onChange({
      sessionId: 'ses-1',
      level: 'detail',
      status: 'completed',
      awaitsInput: false,
    } as never);
    expect(calls).toBe(0);
  });
});
