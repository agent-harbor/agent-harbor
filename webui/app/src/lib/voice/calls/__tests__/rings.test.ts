/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * VCP-M1c: the rings of the user (lib/voice/calls/rings.ts; WebUI-PRD.md
 * WCALL-AREQ1–3): what rings from the ring stream, the answer's order
 * (microphone first, then the answer, and a lost race opens nothing), and
 * the notices a ring shows when it ends.
 *
 * Mocks: the `CallsServices` are a scripted fake, because the units under
 * test are the ViewModel's decisions: the order of the microphone and the
 * answer, and what the user is shown. The hub's side of the same race is
 * tested over real HTTP in crates/ah-rest-server/tests/voice_rings.rs. The
 * fake records every call it gets, and its waits resolve at once.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it, vi } from 'vitest';

import {
  type CallsServices,
  type MicrophoneResult,
  type RespondResult,
  type Ring,
  type RingEvent,
  createRingsVM,
  laterUntil,
} from '../rings';

const urgent: Ring = {
  ringId: 'ring-u',
  kind: 'urgent_call',
  title: 'A force-push to dev',
  situation: 'A session is about to force-push dev.',
  whyNow: 'It starts in ten minutes.',
  reason: 'irreversible_soon',
  urgency: 'critical',
  firstQuestion: 'Stop it?',
  ringEndsAt: '2026-11-27T12:00:45Z',
  engineReady: true,
  openingReady: false,
};

const request: Ring = {
  ...urgent,
  ringId: 'ring-r',
  kind: 'call_request',
  title: 'The fes-m13 landing',
  whyNow: undefined,
  reason: undefined,
  urgency: undefined,
  whoAsks: 'the Manager',
  ringEndsAt: '2026-11-27T12:00:50Z',
};

interface Fake {
  services: CallsServices;
  emit: (event: RingEvent) => void;
  calls: string[];
  respondWith: (result: RespondResult) => void;
  microphoneWith: (result: MicrophoneResult) => void;
  released: () => number;
}

function fake(secureContext = true): Fake {
  const calls: string[] = [];
  let listener: ((event: RingEvent) => void) | undefined;
  let respondResult: RespondResult = { won: true, outcome: 'answered', callId: 'call-1' };
  let released = 0;
  let microphone: MicrophoneResult = {
    granted: true,
    release: () => {
      released += 1;
      calls.push('release');
    },
  };
  return {
    services: {
      surface: { id: 'tab-a', label: 'Firefox on Linux' },
      secureContext,
      subscribeRings(onEvent) {
        listener = onEvent;
        return () => {
          listener = undefined;
          calls.push('unsubscribe');
        };
      },
      async respond(ring, response, until) {
        calls.push(`respond ${ring.ringId} ${response}${until ? ` ${until}` : ''}`);
        return respondResult;
      },
      async requestMicrophone() {
        calls.push('microphone');
        return microphone;
      },
      wait: () => Promise.resolve(),
    },
    emit: event => listener?.(event),
    calls,
    respondWith: result => {
      respondResult = result;
    },
    microphoneWith: result => {
      microphone = result;
    },
    released: () => released,
  };
}

function withVM<T>(
  f: Fake,
  body: (vm: ReturnType<typeof createRingsVM>, onAnswered: ReturnType<typeof vi.fn>) => Promise<T>,
) {
  return createRoot(async dispose => {
    const onAnswered = vi.fn();
    const vm = createRingsVM(f.services, {
      onAnswered,
      now: () => new Date('2026-11-27T10:00:00Z'),
    });
    try {
      return await body(vm, onAnswered);
    } finally {
      vm.dispose();
      dispose();
    }
  });
}

const flush = () => new Promise(resolve => setTimeout(resolve, 0));

describe('createRingsVM', () => {
  it('follows the ring stream: starts, updates and ends, oldest end first', async () => {
    const f = fake();
    await withVM(f, async vm => {
      f.emit({ event: 'ring_started', ring: request });
      f.emit({ event: 'ring_started', ring: urgent });
      expect(vm.shown().map(item => item.ring.ringId)).toEqual(['ring-u', 'ring-r']);
      expect(vm.ringing()).toBe(true);
      f.emit({ event: 'ring_updated', ring: { ...urgent, engineReady: false } });
      expect(vm.shown()[0]?.ring.engineReady).toBe(false);
      f.emit({
        event: 'ring_ended',
        ringId: 'ring-r',
        outcome: 'declined',
        by: { id: 'desk', label: 'Desk' },
      });
      expect(vm.shown().map(item => item.ring.ringId)).toEqual(['ring-u']);
      // An update for a ring not shown is not a start.
      f.emit({ event: 'ring_updated', ring: request });
      expect(vm.shown()).toHaveLength(1);
    });
    expect(f.calls).toContain('unsubscribe');
  });

  it('hands the call the microphone the answer opened, so it is opened once', async () => {
    const f = fake();
    const stream = { getTracks: () => [] } as unknown as MediaStream;
    f.microphoneWith({ granted: true, release: () => {}, stream });
    await withVM(f, async (vm, onAnswered) => {
      f.emit({ event: 'ring_started', ring: urgent });
      await vm.answer('ring-u');
      expect(onAnswered.mock.calls[0]?.[0]?.microphone).toBe(stream);
    });
  });

  it('answers only after the microphone is granted, and hands over the call', async () => {
    const f = fake();
    await withVM(f, async (vm, onAnswered) => {
      f.emit({ event: 'ring_started', ring: urgent });
      expect(f.calls).toEqual([]); // nothing is asked while it rings
      await vm.answer('ring-u');
      expect(f.calls).toEqual(['microphone', 'respond ring-u answer']);
      expect(vm.shown()).toEqual([]);
      expect(onAnswered).toHaveBeenCalledTimes(1);
      expect(onAnswered.mock.calls[0]?.[0]).toMatchObject({
        callId: 'call-1',
        ring: { ringId: 'ring-u' },
      });
      expect(f.released()).toBe(0);
    });
  });

  it('a denied microphone leaves the ring ringing, unanswered, with Later and Text me', async () => {
    const f = fake();
    f.microphoneWith({ granted: false, reason: 'denied' });
    await withVM(f, async (vm, onAnswered) => {
      f.emit({ event: 'ring_started', ring: urgent });
      await vm.answer('ring-u');
      expect(f.calls).toEqual(['microphone']);
      expect(vm.shown()[0]?.notice).toEqual({ kind: 'microphone_blocked', reason: 'denied' });
      expect(vm.ringing()).toBe(true);
      expect(onAnswered).not.toHaveBeenCalled();
      await vm.textMe('ring-u');
      expect(f.calls).toEqual(['microphone', 'respond ring-u text_me']);
    });
  });

  it('a lost race releases the microphone and says where it was answered', async () => {
    const f = fake();
    f.respondWith({ won: false, outcome: 'answered', by: { id: 'phone', label: 'Phone' } });
    // The notice's wait is released by the test, to see the notice and then its leaving.
    let releaseNotice: () => void = () => {};
    f.services.wait = () =>
      new Promise<void>(resolve => {
        releaseNotice = resolve;
      });
    await withVM(f, async (vm, onAnswered) => {
      f.emit({ event: 'ring_started', ring: urgent });
      const answering = vm.answer('ring-u');
      // The stream's end, arriving while this answer is in flight, is left to it.
      f.emit({
        event: 'ring_ended',
        ringId: 'ring-u',
        outcome: 'answered',
        by: { id: 'phone', label: 'Phone' },
      });
      await answering;
      expect(f.released()).toBe(1);
      expect(onAnswered).not.toHaveBeenCalled();
      expect(vm.shown()[0]?.notice).toEqual({ kind: 'answered_elsewhere', by: 'Phone' });
      expect(vm.ringing()).toBe(false);
      releaseNotice();
      await flush();
      expect(vm.shown()).toEqual([]); // the notice leaves after NOTICE_MS
    });
  });

  it('a failed answer releases the microphone, and the ring keeps ringing', async () => {
    const f = fake();
    f.services.respond = async (ring, response) => {
      f.calls.push(`respond ${ring.ringId} ${response}`);
      throw new Error('The hub could not be reached');
    };
    await withVM(f, async (vm, onAnswered) => {
      f.emit({ event: 'ring_started', ring: urgent });
      await vm.answer('ring-u');
      expect(f.calls).toEqual(['microphone', 'respond ring-u answer', 'release']);
      expect(f.released()).toBe(1);
      expect(onAnswered).not.toHaveBeenCalled();
      expect(vm.shown()[0]?.notice).toEqual({
        kind: 'failed',
        message: 'The hub could not be reached',
      });
      expect(vm.ringing()).toBe(true);
    });
  });

  it('an answer that opens no call releases the microphone', async () => {
    const f = fake();
    // The ring ran out while the microphone was being asked for.
    f.respondWith({ won: false, outcome: 'unanswered' });
    f.services.wait = () => new Promise(() => {}); // the notice stays
    await withVM(f, async (vm, onAnswered) => {
      f.emit({ event: 'ring_started', ring: urgent });
      await vm.answer('ring-u');
      expect(f.calls).toEqual(['microphone', 'respond ring-u answer', 'release']);
      expect(f.released()).toBe(1);
      expect(onAnswered).not.toHaveBeenCalled();
      expect(vm.shown()[0]?.notice).toEqual({ kind: 'missed' });
    });
  });

  it('another surface answering shows "Answered on", a timeout shows "Missed call"', async () => {
    const f = fake();
    await withVM(f, async vm => {
      f.emit({ event: 'ring_started', ring: urgent });
      f.emit({ event: 'ring_started', ring: request });
      // Hold the notices: wait never resolves here.
      f.services.wait = () => new Promise(() => {});
      f.emit({
        event: 'ring_ended',
        ringId: 'ring-u',
        outcome: 'answered',
        by: { id: 'phone', label: 'Phone' },
      });
      f.emit({ event: 'ring_ended', ringId: 'ring-r', outcome: 'unanswered' });
      expect(vm.shown().map(item => item.notice)).toEqual([
        { kind: 'answered_elsewhere', by: 'Phone' },
        { kind: 'missed' },
      ]);
      expect(vm.ringing()).toBe(false);
    });
  });

  it('decline, later and text me respond once; text me only on an urgent call', async () => {
    const f = fake();
    f.respondWith({ won: true, outcome: 'declined' });
    await withVM(f, async vm => {
      f.emit({ event: 'ring_started', ring: urgent });
      f.emit({ event: 'ring_started', ring: request });
      await vm.textMe('ring-r');
      expect(f.calls).toEqual([]);
      await vm.later('ring-r', '15m');
      expect(f.calls).toEqual(['respond ring-r later 2026-11-27T10:15:00.000Z']);
      await vm.decline('ring-u');
      expect(f.calls.at(-1)).toBe('respond ring-u decline');
      expect(vm.shown()).toEqual([]);
    });
  });

  it('an insecure page cannot answer', async () => {
    const f = fake(false);
    await withVM(f, async vm => {
      f.emit({ event: 'ring_started', ring: urgent });
      expect(vm.secureContext).toBe(false);
      await vm.answer('ring-u');
      expect(f.calls).toEqual([]);
    });
  });

  it('a failed response is shown and the ring keeps ringing', async () => {
    const f = fake();
    f.services.respond = async () => {
      throw new Error('The hub could not be reached');
    };
    await withVM(f, async vm => {
      f.emit({ event: 'ring_started', ring: urgent });
      await vm.decline('ring-u');
      expect(vm.shown()[0]?.notice).toEqual({
        kind: 'failed',
        message: 'The hub could not be reached',
      });
      expect(vm.ringing()).toBe(true);
    });
  });
});

describe('laterUntil', () => {
  const now = new Date('2026-11-27T10:00:00Z');
  it('offsets from now, and tomorrow morning at 09:00 local', () => {
    expect(laterUntil('15m', now)).toBe('2026-11-27T10:15:00.000Z');
    expect(laterUntil('1h', now)).toBe('2026-11-27T11:00:00.000Z');
    const morning = new Date(laterUntil('tomorrow_morning', now));
    expect(morning.getHours()).toBe(9);
    expect(morning.getMinutes()).toBe(0);
    expect(morning.getTime()).toBeGreaterThan(now.getTime());
  });
});

describe('Show on… (WCALL-AREQ9)', () => {
  it('opens a call shown on this surface, and ignores one shown on another', async () => {
    const f = fake();
    await createRoot(async dispose => {
      const shown: string[] = [];
      const vm = createRingsVM(f.services, {
        onDisplay: call => shown.push(`${call.callId} ${call.title}`),
      });
      f.emit({ event: 'display', callId: 'call-9', title: 'A force-push to dev', surface: 'tv-1' });
      f.emit({ event: 'display', callId: 'call-7', title: 'The release', surface: 'tab-a' });
      await flush();
      expect(shown).toEqual(['call-7 The release']);
      expect(vm.shown()).toEqual([]);
      vm.dispose();
      dispose();
    });
  });
});
