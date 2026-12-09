/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The production `CallsServices` (lib/voice/calls/api-services.ts): the ring
 * stream over `EventSource`, the responses through the REST client, the
 * microphone through `getUserMedia`, and this tab's surface.
 *
 * Mocks, and why: `EventSource` and `getUserMedia` are browser objects jsdom
 * does not have, and a real microphone must never open in an automated run
 * (the voice drivers' rules), so both are small fakes whose calls the tests
 * read. The REST client is a fake with the two methods the services call;
 * what those methods send is the REST client's own test
 * (js-libs/rest-client/src/voice-rings.test.ts).
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { createApiCallsServices, type CallsApi } from '../api-services';
import type { RingEvent } from '../rings';
import { CALL_AUDIO } from '../media';

class FakeEventSource {
  static instances: FakeEventSource[] = [];
  readonly url: string;
  closed = false;
  readonly listeners = new Map<string, ((event: MessageEvent<string>) => void)[]>();
  constructor(url: string) {
    this.url = url;
    FakeEventSource.instances.push(this);
  }
  addEventListener(name: string, listener: (event: MessageEvent<string>) => void) {
    this.listeners.set(name, [...(this.listeners.get(name) ?? []), listener]);
  }
  close() {
    this.closed = true;
  }
  send(name: string, data: string) {
    for (const listener of this.listeners.get(name) ?? []) {
      listener(new MessageEvent(name, { data }));
    }
  }
}

const ring = {
  ringId: 'urgent-1',
  kind: 'urgent_call' as const,
  title: 'Build broke',
  situation: 'The release build failed.',
  ringEndsAt: '2026-11-30T10:00:45Z',
  engineReady: true,
  openingReady: true,
};

function fakeApi(): CallsApi & { respondToVoiceRing: ReturnType<typeof vi.fn> } {
  return {
    voiceRingEventsUrl: () => '/api/v1/voice/rings/events',
    respondToVoiceRing: vi.fn(async () => ({ won: true as const, outcome: 'answered' as const })),
  };
}

function storage(): Storage {
  const values = new Map<string, string>();
  return {
    get length() {
      return values.size;
    },
    clear: () => values.clear(),
    getItem: key => values.get(key) ?? null,
    key: index => [...values.keys()][index] ?? null,
    removeItem: key => void values.delete(key),
    setItem: (key, value) => void values.set(key, value),
  };
}

describe('the production calls services', () => {
  beforeEach(() => {
    FakeEventSource.instances = [];
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it('follows the ring stream, passing on ring frames and dropping the rest', () => {
    const services = createApiCallsServices(fakeApi(), {
      EventSource: FakeEventSource as unknown as typeof EventSource,
      storage: storage(),
      userAgent: 'Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0',
    });
    const seen: RingEvent[] = [];
    const unsubscribe = services.subscribeRings(event => seen.push(event));
    const source = FakeEventSource.instances[0];
    expect(source?.url).toBe('/api/v1/voice/rings/events');

    source?.send('ring_started', JSON.stringify({ ring }));
    source?.send('ring_started', '{not json');
    source?.send('ring_ended', JSON.stringify({ ringId: 'urgent-1', outcome: 'declined' }));
    expect(seen).toEqual([
      { event: 'ring_started', ring },
      { event: 'ring_ended', ringId: 'urgent-1', outcome: 'declined' },
    ]);

    unsubscribe();
    expect(source?.closed).toBe(true);
    source?.send('ring_started', JSON.stringify({ ring }));
    expect(seen).toHaveLength(2);
  });

  const desktop = {
    width: 1440,
    secureContext: true,
    hasGetUserMedia: true,
    maxTouchPoints: 0,
    finePointer: true,
    standalone: false,
    largeScreen: false,
    hidden: false,
  };

  function declaringApi(refuse = false) {
    const declared: [string, unknown][] = [];
    const api = {
      ...fakeApi(),
      voiceRingEventsUrl: (surface?: string) =>
        `/api/v1/voice/rings/events${surface ? `?surface=${surface}` : ''}`,
      declareVoiceSurface: vi.fn(async (id: string, body: unknown) => {
        declared.push([id, body]);
        if (refuse) throw new Error('refused');
        return undefined;
      }),
    };
    return { api, declared };
  }

  it("vcp_m1i_declares_this_tab's_surface_then_follows_the_ring_stream_naming_it", async () => {
    const { api, declared } = declaringApi();
    const services = createApiCallsServices(api, {
      EventSource: FakeEventSource as unknown as typeof EventSource,
      storage: storage(),
      userAgent: 'Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0',
      deviceName: 'Kitchen laptop',
      environment: desktop,
    });
    expect(services.surface.label).toBe('Kitchen laptop');
    const unsubscribe = services.subscribeRings(() => {});
    await vi.waitFor(() => expect(FakeEventSource.instances).toHaveLength(1));
    expect(declared).toEqual([
      [
        services.surface.id,
        {
          label: 'Kitchen laptop',
          kind: 'browser',
          mic: true,
          speaker: true,
          screen: 'desktop',
          inputs: ['keyboard', 'pointer'],
        },
      ],
    ]);
    expect(FakeEventSource.instances[0]?.url).toBe(
      `/api/v1/voice/rings/events?surface=${services.surface.id}`,
    );
    unsubscribe();
  });

  it('a refused declaration still follows the ring stream', async () => {
    const { api } = declaringApi(true);
    const services = createApiCallsServices(api, {
      EventSource: FakeEventSource as unknown as typeof EventSource,
      storage: storage(),
      userAgent: '',
      environment: desktop,
    });
    services.subscribeRings(() => {});
    await vi.waitFor(() => expect(FakeEventSource.instances).toHaveLength(1));
  });

  it('unsubscribing before the declaration is answered opens no stream', async () => {
    const { api } = declaringApi();
    const services = createApiCallsServices(api, {
      EventSource: FakeEventSource as unknown as typeof EventSource,
      storage: storage(),
      userAgent: '',
      environment: desktop,
    });
    services.subscribeRings(() => {})();
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(FakeEventSource.instances).toHaveLength(0);
  });

  it('follows nothing where there is no EventSource (server rendering)', () => {
    const services = createApiCallsServices(fakeApi(), { storage: storage(), userAgent: '' });
    expect(() => services.subscribeRings(() => undefined)()).not.toThrow();
  });

  it('responds from this tab, which keeps one surface id for its life', async () => {
    const api = fakeApi();
    const tabStorage = storage();
    const options = {
      EventSource: FakeEventSource as unknown as typeof EventSource,
      storage: tabStorage,
      userAgent:
        'Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) AppleWebKit/605 Version/17 Safari/605',
    };
    const services = createApiCallsServices(api, options);
    expect(services.surface.label).toBe('Safari on macOS');
    expect(services.surface.id).toMatch(/^web-/);
    // A reload of the tab is the same surface; another tab is another one.
    expect(createApiCallsServices(api, options).surface.id).toBe(services.surface.id);
    expect(createApiCallsServices(api, { ...options, storage: storage() }).surface.id).not.toBe(
      services.surface.id,
    );

    await services.respond(ring, 'later', '2026-11-30T11:00:00Z');
    expect(api.respondToVoiceRing).toHaveBeenCalledWith(
      ring,
      'later',
      services.surface,
      '2026-11-30T11:00:00Z',
    );
  });

  it('names the browser and the system of the tab', () => {
    const label = (userAgent: string) =>
      createApiCallsServices(fakeApi(), { storage: storage(), userAgent }).surface.label;
    expect(label('Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0')).toBe(
      'Firefox on Linux',
    );
    expect(
      label(
        'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/131.0 Safari/537.36 Edg/131.0',
      ),
    ).toBe('Edge on Windows');
    expect(
      label('Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 Chrome/131.0 Mobile Safari/537.36'),
    ).toBe('Chrome on Android');
    expect(label('')).toBe('This browser');
  });

  it('asks for the microphone as the call uses it, keeps its stream, and releases every track it got', async () => {
    const stop = vi.fn();
    const stream = { getTracks: () => [{ stop }, { stop }] };
    const getUserMedia = vi.fn(async () => stream);
    const services = createApiCallsServices(fakeApi(), {
      storage: storage(),
      userAgent: '',
      mediaDevices: { getUserMedia } as unknown as MediaDevices,
    });
    const result = await services.requestMicrophone();
    // The call's own constraints, so this stream is the call's capture and the
    // microphone is opened once (WCALL-AREQ2).
    expect(getUserMedia).toHaveBeenCalledWith({ audio: CALL_AUDIO });
    expect(result.granted).toBe(true);
    if (result.granted) expect(result.stream).toBe(stream);
    if (result.granted) result.release();
    expect(stop).toHaveBeenCalledTimes(2);
  });

  it('tells a refused microphone from a missing one', async () => {
    const refused = Object.assign(new Error('no'), { name: 'NotAllowedError' });
    const missing = Object.assign(new Error('none'), { name: 'NotFoundError' });
    const ask = (mediaDevices?: MediaDevices) =>
      createApiCallsServices(fakeApi(), {
        storage: storage(),
        userAgent: '',
        ...(mediaDevices ? { mediaDevices } : {}),
      }).requestMicrophone();
    await expect(
      ask({ getUserMedia: vi.fn().mockRejectedValue(refused) } as unknown as MediaDevices),
    ).resolves.toEqual({ granted: false, reason: 'denied' });
    await expect(
      ask({ getUserMedia: vi.fn().mockRejectedValue(missing) } as unknown as MediaDevices),
    ).resolves.toEqual({ granted: false, reason: 'unavailable' });
    await expect(ask()).resolves.toEqual({ granted: false, reason: 'unavailable' });
  });

  it('waits on the clock', async () => {
    vi.useFakeTimers();
    const services = createApiCallsServices(fakeApi(), { storage: storage(), userAgent: '' });
    let done = false;
    void services.wait(5_000).then(() => {
      done = true;
    });
    await vi.advanceTimersByTimeAsync(4_999);
    expect(done).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    expect(done).toBe(true);
  });
});
