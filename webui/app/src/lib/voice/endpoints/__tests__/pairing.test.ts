/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The pairing screen's logic (specs/Voice-Apps.md § Pairing and signed
 * requests, step 4 and "Unpairing"; specs/WebUI-PRD.md WCALL-AREQ11): the
 * waiting list and its reads, the typed code and room, each answer the hub
 * gives, and the registry.
 *
 * The services are fakes: these tests pin what the screen does with each
 * answer, and the timer is driven by hand. The answers themselves are the
 * hub's, pinned by js-libs/rest-client/src/voice-endpoints.test.ts and the
 * end-to-end pairing test against a real hub.
 */

import { describe, expect, it, vi } from 'vitest';

import type {
  VoiceEndpoint,
  VoiceEndpointConfirm,
  VoiceEndpointPairing,
} from '@agent-harbor/rest-client';

import {
  PAIRING_POLL_MS,
  createPairingVM,
  minutesLeft,
  normalizedCode,
  normalizedRoom,
  type PairingServices,
} from '../pairing';

const NOT_SERVED = new Error('voice endpoints are not served here');

function pairing(id: string, deviceName = `Device ${id}`): VoiceEndpointPairing {
  return {
    pairingId: id,
    deviceName,
    surface: { mic: true, speaker: true, screen: 'none' },
    expiresAt: '2026-12-25T10:05:00Z',
  };
}

function endpoint(id: string, room: string): VoiceEndpoint {
  return {
    endpointId: id,
    deviceName: `Endpoint ${id}`,
    room,
    surface: { mic: true, speaker: true },
    pairedAt: '2026-12-25T10:00:00Z',
    lastSeenAt: null,
  };
}

/** Fake services: queued answers per route, and a timer run by `tick()`. */
function fakes(options: { pairings?: VoiceEndpointPairing[][]; endpoints?: VoiceEndpoint[] } = {}) {
  const pairingReads = [...(options.pairings ?? [[]])];
  let lastPairings: VoiceEndpointPairing[] = pairingReads[0] ?? [];
  const timers: { run: () => void; ms: number }[] = [];
  const services = {
    listPairings: vi.fn(async (): Promise<VoiceEndpointPairing[]> => {
      if (pairingReads.length) lastPairings = pairingReads.shift() ?? [];
      return lastPairings;
    }),
    listEndpoints: vi.fn(async () => options.endpoints ?? []),
    confirm: vi.fn(
      async (_id: string, _code: string, _room: string): Promise<VoiceEndpointConfirm> => ({
        outcome: 'wrong_code',
        cancelled: false,
      }),
    ),
    cancel: vi.fn(async (_id: string) => undefined),
    setRoom: vi.fn(async (id: string, room: string) => endpoint(id, room)),
    unpair: vi.fn(async (_id: string) => undefined),
    isNotServed: (error: unknown) => error === NOT_SERVED,
    setTimer: vi.fn((run: () => void, ms: number) => {
      timers.push({ run, ms });
      return timers.length;
    }),
    clearTimer: vi.fn(),
  } satisfies PairingServices;
  const flush = () => new Promise(resolve => setTimeout(resolve, 0));
  const tick = async () => {
    const next = timers.shift();
    next?.run();
    await flush();
  };
  return { services, timers, tick, flush };
}

describe('the typed code and room', () => {
  it('sends a code only as six digits, with whitespace removed as the hub does', () => {
    expect(normalizedCode('012345')).toBe('012345');
    expect(normalizedCode(' 012 345 ')).toBe('012345');
    expect(normalizedCode('12345')).toBeNull();
    expect(normalizedCode('1234567')).toBeNull();
    expect(normalizedCode('12345a')).toBeNull();
    expect(normalizedCode('')).toBeNull();
  });

  it('takes a room the hub accepts: 1 to 64 characters, no control characters, quotes or backslashes', () => {
    expect(normalizedRoom('  kitchen ')).toBe('kitchen');
    expect(normalizedRoom('Kinderzimmer – oben')).toBe('Kinderzimmer – oben');
    expect(normalizedRoom('x'.repeat(64))).toBe('x'.repeat(64));
    expect(normalizedRoom('x'.repeat(65))).toBeNull();
    expect(normalizedRoom('   ')).toBeNull();
    expect(normalizedRoom('a"b')).toBeNull();
    expect(normalizedRoom('a\\b')).toBeNull();
    expect(normalizedRoom('a\nb')).toBeNull();
  });

  it('counts whole minutes left, rounded up, and none once expired', () => {
    const now = Date.parse('2026-12-25T10:00:00Z');
    expect(minutesLeft('2026-12-25T10:05:00Z', now)).toBe(5);
    expect(minutesLeft('2026-12-25T10:00:01Z', now)).toBe(1);
    expect(minutesLeft('2026-12-25T09:59:59Z', now)).toBe(0);
    expect(minutesLeft('not a time', now)).toBe(0);
  });
});

describe('the waiting list', () => {
  it(`reads both lists at start, then the waiting list every ${PAIRING_POLL_MS} ms`, async () => {
    const f = fakes({
      pairings: [[pairing('p1')], [pairing('p1'), pairing('p2')]],
      endpoints: [endpoint('e1', 'kitchen'), endpoint('e2', 'hall'), endpoint('e3', 'kitchen')],
    });
    const vm = createPairingVM(f.services);
    vm.start();
    await f.flush();
    expect(vm.served()).toBe('served');
    expect(vm.pairings().map(p => p.pairingId)).toEqual(['p1']);
    expect(vm.rooms()).toEqual(['hall', 'kitchen']);
    expect(f.timers.map(t => t.ms)).toEqual([PAIRING_POLL_MS]);
    await f.tick();
    expect(vm.pairings().map(p => p.pairingId)).toEqual(['p1', 'p2']);
    expect(f.services.listEndpoints).toHaveBeenCalledTimes(1);
    vm.stop();
    expect(f.services.clearTimer).toHaveBeenCalled();
  });

  it('says a pairing that left the list by itself has ended, until dismissed', async () => {
    const f = fakes({ pairings: [[pairing('p1')], []] });
    const vm = createPairingVM(f.services);
    vm.start();
    await f.flush();
    await f.tick();
    expect(vm.pairings()).toEqual([]);
    expect(vm.closed()).toEqual([{ pairing: pairing('p1'), reason: 'ended' }]);
    vm.dismissClosed('p1');
    expect(vm.closed()).toEqual([]);
  });

  it('hides the screen and stops reading where the hub does not serve the routes', async () => {
    const f = fakes();
    f.services.listPairings.mockRejectedValueOnce(NOT_SERVED);
    const vm = createPairingVM(f.services);
    vm.start();
    await f.flush();
    expect(vm.served()).toBe('not_served');
    expect(f.timers).toEqual([]);
  });

  it('keeps the list through a failed read, and reads again', async () => {
    const f = fakes({ pairings: [[pairing('p1')]] });
    const vm = createPairingVM(f.services);
    vm.start();
    await f.flush();
    f.services.listPairings.mockRejectedValueOnce(new Error('network'));
    await f.tick();
    expect(vm.pairings().map(p => p.pairingId)).toEqual(['p1']);
    expect(f.timers).toHaveLength(1);
  });
});

describe('confirming with the typed code', () => {
  async function started(...ids: string[]) {
    const f = fakes({ pairings: [ids.map(id => pairing(id))] });
    const vm = createPairingVM(f.services);
    vm.start();
    await f.flush();
    return { f, vm };
  }

  it('does not send a code that is not six digits, nor an empty room: no try is used', async () => {
    const { f, vm } = await started('p1');
    await vm.confirm('p1', '12345', 'kitchen');
    expect(vm.notice('p1')).toEqual({ kind: 'code_format' });
    await vm.confirm('p1', '123456', '  ');
    expect(vm.notice('p1')).toEqual({ kind: 'room_format' });
    expect(f.services.confirm).not.toHaveBeenCalled();
  });

  it('pairs on a matching code: the pairing leaves, the endpoint joins the registry', async () => {
    const { f, vm } = await started('p1', 'p2');
    f.services.confirm.mockResolvedValueOnce({
      outcome: 'paired',
      endpoint: endpoint('e1', 'kitchen'),
    });
    await vm.confirm('p1', ' 012 345', ' kitchen ');
    expect(f.services.confirm).toHaveBeenCalledWith('p1', '012345', 'kitchen');
    expect(vm.pairings().map(p => p.pairingId)).toEqual(['p2']);
    expect(vm.endpoints()).toEqual([endpoint('e1', 'kitchen')]);
    expect(vm.closed()).toEqual([{ pairing: pairing('p1'), reason: 'paired' }]);
  });

  it('says a wrong code on its row, and the third closes the pairing', async () => {
    const { f, vm } = await started('p1');
    await vm.confirm('p1', '000000', 'kitchen');
    expect(vm.notice('p1')).toEqual({ kind: 'wrong_code' });
    expect(vm.pairings()).toHaveLength(1);
    f.services.confirm.mockResolvedValueOnce({ outcome: 'wrong_code', cancelled: true });
    await vm.confirm('p1', '000000', 'kitchen');
    expect(vm.pairings()).toEqual([]);
    expect(vm.notice('p1')).toBeUndefined();
    expect(vm.closed()).toEqual([{ pairing: pairing('p1'), reason: 'three_wrong_codes' }]);
  });

  it('closes a pairing that ended meanwhile', async () => {
    const { f, vm } = await started('p1');
    f.services.confirm.mockResolvedValueOnce({ outcome: 'ended', status: 410 });
    await vm.confirm('p1', '123456', 'kitchen');
    expect(vm.closed()).toEqual([{ pairing: pairing('p1'), reason: 'ended' }]);
  });

  it('says a failed confirm on its row and keeps the pairing', async () => {
    const { f, vm } = await started('p1');
    f.services.confirm.mockRejectedValueOnce(new Error('network'));
    await vm.confirm('p1', '123456', 'kitchen');
    expect(vm.notice('p1')).toEqual({ kind: 'failed' });
    expect(vm.pairings()).toHaveLength(1);
  });

  it('never puts a paired pairing back from a read that started before the answer', async () => {
    // The hub still listed p1 when this read was answered.
    const { f, vm } = await started('p1');
    f.services.confirm.mockResolvedValueOnce({
      outcome: 'paired',
      endpoint: endpoint('e1', 'kitchen'),
    });
    await vm.confirm('p1', '123456', 'kitchen');
    f.services.listPairings.mockResolvedValueOnce([pairing('p1')]);
    await f.tick();
    expect(vm.pairings()).toEqual([]);
    expect(vm.closed()).toEqual([{ pairing: pairing('p1'), reason: 'paired' }]);
  });

  it('sends one confirm at a time per pairing', async () => {
    const { f, vm } = await started('p1');
    let answer: (value: VoiceEndpointConfirm) => void = () => {};
    f.services.confirm.mockImplementationOnce(
      () => new Promise<VoiceEndpointConfirm>(resolve => (answer = resolve)),
    );
    const first = vm.confirm('p1', '123456', 'kitchen');
    expect(vm.busy('p1')).toBe(true);
    await vm.confirm('p1', '123456', 'kitchen');
    expect(f.services.confirm).toHaveBeenCalledTimes(1);
    answer({ outcome: 'wrong_code', cancelled: false });
    await first;
    expect(vm.busy('p1')).toBe(false);
  });

  it('cancels a pairing on request', async () => {
    const { f, vm } = await started('p1');
    await vm.cancel('p1');
    expect(f.services.cancel).toHaveBeenCalledWith('p1');
    expect(vm.closed()).toEqual([{ pairing: pairing('p1'), reason: 'cancelled' }]);
  });
});

describe('the registry', () => {
  it('changes a room, refusing one the hub would refuse', async () => {
    const f = fakes({ endpoints: [endpoint('e1', 'kitchen')] });
    const vm = createPairingVM(f.services);
    await vm.refresh();
    expect(await vm.setRoom('e1', ' hall ')).toBe(true);
    expect(f.services.setRoom).toHaveBeenCalledWith('e1', 'hall');
    expect(vm.endpoints()).toEqual([endpoint('e1', 'hall')]);
    expect(await vm.setRoom('e1', '')).toBe(false);
    expect(f.services.setRoom).toHaveBeenCalledTimes(1);
  });

  it('unpairs an endpoint, and keeps it when the hub refuses', async () => {
    const f = fakes({ endpoints: [endpoint('e1', 'kitchen'), endpoint('e2', 'hall')] });
    const vm = createPairingVM(f.services);
    await vm.refresh();
    f.services.unpair.mockRejectedValueOnce(new Error('no such endpoint'));
    expect(await vm.unpair('e1')).toBe(false);
    expect(vm.endpoints()).toHaveLength(2);
    expect(await vm.unpair('e1')).toBe(true);
    expect(vm.endpoints().map(e => e.endpointId)).toEqual(['e2']);
  });
});
